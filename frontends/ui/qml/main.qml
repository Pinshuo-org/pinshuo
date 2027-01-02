import QtQuick
import pinshuo.ui

// Candidate card, voice capsule and status notices. All content comes from the UiBridge properties (computed on the Rust side from the protocol's Scene).
//
// Visuals and motion are taken from the Taijie input method (taijie-candidates, taijie-voice-hud); the comparison checklist is in docs/ui-parity-taijie.md:
//   - Colors, fonts and animation speed follow the system (ui.theme; computed on the Rust side by theme.rs from kdeglobals and fcitx5's classicui.conf);
//   - Candidate card: spring entry, rows appear one by one with a stagger, number badges and the "空格" label, preedit letters rise in one by one, words pending confirmation in the cumulative line are underlined, the highlight block moves with a spring;
//   - Voice: dark capsule (dot, two halo rings, 7 bars that jump with the volume), spring entry, a green tick and spreading ring on completion, a shake when it did not hear clearly;
//   - Multi-backend pinyin (decisions 0009, 0014): a dot matrix on the right of each candidate row (one fixed column per engine: filled = gave it, hollow = did not give it, dash = dropped out), and the "优选" label on the first item;
//     (the main engine's first item, or majority agreement), and at the bottom the engine strip (the row that is highlighted lights the engines that gave it; a chip shakes when an engine drops out midway). Not shown with a single backend;
//   - Multi-engine (decision 0007): one channel per engine; when the results disagree, a choice card (numbers, diff marks, folding, countdown bar, key hints),
//     visuals taken from the DUAL_* channels and the picker window of Taijie's taijie-voice-hud. Not shown with a single engine; the capsule stays as it is.
// Window: in overlay mode (ui.overlayMode is not 0) it does not take focus, stays on top and is click-through, and is placed by the caret, the system candidate window (Wayland) or the fallback position.
// The window size changes only with "which panel is showing", not with the animation: animation happens only inside the window, so the compositor does not resize the window on every frame.
Window {
    id: root
    objectName: "pinshuoOverlay"

    // ---- Appearance ----
    readonly property var defaultPal: ({
        dark: true, surface: "#2b2d31", text: "#f2f3f5", mute: "#a6abb3", accent: "#3daee9", onAccent: "#101214",
        hl: "#34476b", hlText: "#ffffff", capBg: "#3b4252", capText: "#cfd4dc", fresh: "#6cc0ee", pending: "#6cc0ee",
        family: "Noto Sans CJK SC", fontPx: 20, factor: 1
    })
    readonly property var pal: {
        if (ui.theme === "") return defaultPal
        try { return JSON.parse(ui.theme) } catch (e) { return defaultPal }
    }
    readonly property real k: pal.factor
    readonly property bool calm: k <= 0
    function dur(ms) { return calm ? 1 : Math.max(1, Math.round(ms * k)) }
    function clamp(v, lo, hi) { return Math.max(lo, Math.min(v, hi)) }

    // ---- Candidate card size (scales with font size) ----
    readonly property real fs: pal.fontPx
    readonly property real pad: 8
    readonly property real rowH: Math.round(fs * 2)
    readonly property real rowGap: 2
    readonly property real preH: Math.round(fs * 1.5)
    readonly property real gap: 6
    readonly property int maxRows: Math.max(5, Math.min(9, cands.length))
    readonly property real footH: Math.round(fs * 1.3)
    readonly property int accMaxLines: 2
    readonly property real accLineH: Math.round(fs * 1.5)
    readonly property real accGap: 8
    readonly property real shadowPad: 14          // The window is this much larger than the card on each side, for the shadow
    readonly property real cardMaxW: 560
    // When candidate text is too long for one line, it wraps and shows all of its content. Each extra line adds one candLineH.
    // The window opens at its maximum height (placement and flipping look only at cardMaxH): cardMaxH grows only when a wrap really happens (layExtra rows, with hold, so it does not jitter during fast typing),
    // and without a wrap it is as before, so a short candidate is not flipped above the caret because of reserved wrap height.
    // All rows together can add at most extraLinesMax lines, and a single candidate at most rowMaxLines lines (only longer than that gets an ellipsis); the extra lines go first to the highlighted candidate, then to the others in order.
    readonly property real candLineH: Math.round(fs * 1.35)
    readonly property int extraLinesMax: 8
    readonly property int rowMaxLines: 9
    readonly property real cardMaxH: pad * 2 + accMaxLines * accLineH + accGap + preH + gap + maxRows * rowH + (maxRows - 1) * rowGap + layExtra * candLineH + footH

    // ---- Candidate card state ----
    property bool cardShown: false              // The card is still on screen (including the pause before it leaves)
    property var cands: []
    property var cThumbs: []
    property int hlIdx: 0
    property int pageNo: 1
    property int pageTotal: 1
    property bool strip: false                  // Between words: only the cumulative line is left
    property string acc: ""                     // Text committed in this round
    property string lastCommit: ""              // The most recently committed segment: falls from the accent color back to the text color
    property real fresh: 0                      // 1 just after a commit, falling to 0
    property int pickIdx: -1
    property bool entering: false               // The first half second of a round of input: the entry animation
    property real appear: 0                     // 0 hidden .. 1 shown (the spring overshoots 1 on entry)
    property real lift: 0                       // Exit offset: confirming floats up, cancelling sinks down
    property bool leaveConfirmed: false
    property var widths: [0, 0, 0, 0, 0, 0, 0, 0, 0]
    property real maxRowW: 0
    property var natLines: [1, 1, 1, 1, 1, 1, 1, 1, 1]      // Each row's candidate text is laid out at its own width, and counts how many lines it needs (each row measures itself and reports it)
    property var rowHs: [0, 0, 0, 0, 0, 0, 0, 0, 0]         // The current height of each row (rows report it; a row not present is 0)
    function setNatLines(i, n) { if (natLines[i] === n) return; var a = natLines.slice(); a[i] = n; natLines = a }
    function setRowH(i, h) { if (rowHs[i] === h) return; var a = rowHs.slice(); a[i] = h; rowHs = a }
    // Lines given to each row: the highlighted one first, then in order; the total of extra lines never exceeds extraLinesMax.
    readonly property var rowAlloc: {
        var out = [1, 1, 1, 1, 1, 1, 1, 1, 1]
        var left = extraLinesMax
        var order = [hlRow]
        for (var i = 0; i < Math.min(maxRows, cands.length); ++i) if (i !== hlRow) order.push(i)
        for (var k = 0; k < order.length; ++k) {
            const idx = order[k]
            if (idx >= cands.length) continue
            const give = Math.min(Math.max(1, Math.min(natLines[idx], rowMaxLines)) - 1, left)
            out[idx] = 1 + give
            left -= give
        }
        return out
    }
    readonly property int extraNow: { var n = 0; for (var i = 0; i < Math.min(maxRows, cands.length); ++i) n += rowAlloc[i] - 1; return n }
    property int holdExtra: 0
    property int peakExtra: 0
    readonly property int layExtra: layStrip ? extraNow : Math.max(extraNow, holdExtra)
    function rowHeightOf(i) { return i < cands.length && rowHs[i] > 0 ? rowHs[i] : rowH }
    // Distance of each row's top edge from the top edge of the first row
    readonly property var rowTops: {
        var out = [], y = 0
        for (var i = 0; i < maxRows; ++i) { out.push(y); y += rowHeightOf(i) + rowGap }
        return out
    }

    // ---- Multi-backend pinyin (decisions 0009, 0014): who gave which candidate, who is taking part, and why the first item is what it is ----
    // Present only when the Gateway carries at least two lanes; with a single backend these are all empty, and the card is as before.
    // Each lane has a fixed column: the dot matrix on the right of the candidate rows and the engine strip at the bottom use the same order, so the same engine is in the same column on every row.
    property var cSrc: []                       // Aligned with cands; each item is { ids: [...] }
    property var pLanes: []                     // One item per lane: { id, name, color, on }
    property string lanesRaw: ""                // The raw text parsed last time: not rebuilt if unchanged, so the animation is not replayed on every key
    property string srcRaw: ""
    property int pPref: 0                       // 0 none, 1 the main engine's first item, 2 majority agreement
    property int dropSeq: 0                     // Incremented when an engine drops out midway; the engine strip shakes in response
    property var dropIds: []
    property int joinSeq: 0
    property var joinIds: []
    readonly property bool multiPinyin: pLanes.length >= 2
    // When the source count does not match the candidate count, cSrc is empty: the engine strip is still drawn, but the rows draw no dots (a hollow circle would be read as "did not give it", which would be a lie).
    readonly property bool hasSrc: multiPinyin && cSrc.length > 0
    readonly property real footGap: multiPinyin ? 6 : 0   // A little extra space between the engine strip and the last row
    readonly property int activeLanes: { var n = 0; for (var i = 0; i < pLanes.length; ++i) if (pLanes[i].on) n++; return n }
    readonly property real dotD: Math.round(fs * 0.42)
    // Dot matrix column width: with many engines or a large font, the columns narrow first (to dotD + 2 at minimum), so the candidate text keeps at least minTextW,
    // so the matrix does not squeeze the text into an ellipsis, nor push past the card's right edge.
    readonly property real minTextW: Math.round(fs * 6)
    readonly property real prefReserve: 112                 // The "优选" label on the first row takes at most this width (a fixed value: the column width does not change when the label appears or disappears)
    readonly property real rowFixedW: 12 + 24 + 10 + 14 + 12 + spaceCapW + 4 + 6   // Fixed width in a row besides the text, the preferred label and the dot matrix
    readonly property real matrixBudget: cardMaxW - pad * 2 - rowFixedW - minTextW - prefReserve
    readonly property real slotW: Math.max(dotD + 2, Math.min(dotD + 8, (matrixBudget - 12) / Math.max(1, pLanes.length)))
    readonly property real matrixW: hasSrc ? pLanes.length * slotW + 12 : 0
    readonly property real spaceCapW: spaceMeasure.implicitWidth + 14
    readonly property real prefW: prefMeasure.implicitWidth + 16
    readonly property string prefLabel: pPref === 2 ? "优选 · 多数一致" : (pPref === 1 ? "优选 · 主引擎" : "")
    // On a light card the engines' bright colors (taken from the dark voice panel) are too pale: darken them a little to get enough contrast.
    function dotTone(c) { return pal.dark ? Qt.color(c) : Qt.darker(Qt.color(c), 1.45) }
    function supports(i, id) {
        const e = i >= 0 && i < cSrc.length ? cSrc[i] : null
        return e !== null && e.ids.indexOf(id) >= 0
    }
    // For screen readers and snapshots: who is taking part and who has dropped out.
    readonly property string laneSummary: {
        if (!multiPinyin) return ""
        var on = [], off = []
        for (var i = 0; i < pLanes.length; ++i) (pLanes[i].on ? on : off).push(pLanes[i].name)
        return "多路并行：" + on.join("、") + "参与" + (off.length ? "；" + off.join("、") + "已退出" : "")
    }
    function noteLanes() {
        const raw = ui.pinyinLanes
        const srcNow = ui.candSources
        if (raw === lanesRaw && srcNow === srcRaw) return
        var next = []
        if (raw !== "") { try { next = JSON.parse(raw) } catch (e) { next = [] } }
        // Dropping out and rejoining count only when there is already an earlier list (within the same continuous input); the first appearance does not count.
        if (pLanes.length > 0 && next.length > 0) {
            var was = {}, drop = [], join = []
            for (var i = 0; i < pLanes.length; ++i) was[pLanes[i].id] = pLanes[i].on
            for (var j = 0; j < next.length; ++j) {
                const prev = was[next[j].id]
                if (prev === true && !next[j].on) drop.push(next[j].id)
                else if (prev === false && next[j].on) join.push(next[j].id)
            }
            if (drop.length > 0) { dropIds = drop; dropSeq++ }
            if (join.length > 0) { joinIds = join; joinSeq++ }
        }
        if (raw !== lanesRaw) { lanesRaw = raw; pLanes = next; noteChipWidths() }
        if (srcNow !== srcRaw) {
            srcRaw = srcNow
            var src = []
            if (srcNow !== "") { try { src = JSON.parse(srcNow) } catch (e) { src = [] } }
            cSrc = src
        }
    }
    function clearLanes() { lanesRaw = ""; srcRaw = ""; pLanes = []; cSrc = []; pPref = 0; chipFullWs = [] }

    // ---- Engine strip layout: when there are too many engines for one row, the chips shrink to dots only, and only the provider of the highlighted candidate keeps its name ----
    // The engine strip and the page number share one row at the bottom of the card, and its width cannot exceed the card (capped at cardMaxW). The chip name widths are measured here (independent of the card width, to avoid a binding loop).
    readonly property real chipGap: 6
    readonly property real chipDotW: dotD + 16              // Dot-only chip: 8 on each side
    property var chipFullWs: []                             // Chip width with the name for each lane, aligned with pLanes
    TextMetrics {
        id: chipMetrics
        font.family: root.pal.family
        font.pixelSize: Math.round(root.fs * 0.55)
        font.weight: Font.Medium                            // Measured at the widest weight, so it still fits when the weight increases on highlight
        onFontChanged: root.noteChipWidths()                // When the font or size changes (theme refresh), measure again
    }
    function noteChipWidths() {
        var ws = []
        for (var i = 0; i < pLanes.length; ++i) {
            chipMetrics.text = pLanes[i].name + (pLanes[i].on ? "" : " 退出")
            ws.push(Math.ceil(chipMetrics.advanceWidth) + dotD + 26)
        }
        chipFullWs = ws
    }
    onFsChanged: noteChipWidths()
    onPalChanged: noteChipWidths()
    function chipFullW(i) { return i < chipFullWs.length ? chipFullWs[i] : chipDotW + 48 }
    readonly property real pageReserve: pageTotal > 1 ? pageLabel.width + 12 : 0
    readonly property real chipsAvail: cardMaxW - pad * 2 - 24 - pageReserve
    readonly property real chipsFullSum: {
        var sum = 0
        for (var i = 0; i < pLanes.length; ++i) sum += chipFullW(i)
        return sum + Math.max(0, pLanes.length - 1) * chipGap
    }
    readonly property bool chipsCompact: multiPinyin && chipsFullSum > chipsAvail
    // In compact mode, which chips keep their names: the engines that gave the highlighted candidate, in column order, as far as they fit; the rest keep only dots (a dropped-out engine is a hollow dashed circle).
    readonly property var chipNamed: {
        var out = []
        var budget = chipsAvail - (pLanes.length * chipDotW + Math.max(0, pLanes.length - 1) * chipGap)
        for (var i = 0; i < pLanes.length; ++i) {
            var named = !chipsCompact
            if (chipsCompact && pLanes[i].on && supports(hlRow, pLanes[i].id)) {
                const extra = chipFullW(i) - chipDotW
                if (extra <= budget) { named = true; budget -= extra }
            }
            out.push(named)
        }
        return out
    }

    // ---- Layout hold: while typing fast, the candidate count, page count and width change on every key; the card's shape should not jump along ----
    // Take "the largest demand in roughly the last second": growing applies at once, shrinking waits (it fits only after the window flips a page),
    // so during a run of fast keys the height and width stay constant, and shrink slowly only after typing stops. When only the cumulative line remains between words, it also hides one beat late.
    readonly property int relaxMs: 900          // Hold window: a demand to shrink lasts at least this long
    readonly property int stripHoldMs: 700      // Only the cumulative line between words: the card hides this much later
    readonly property int enterDelayMs: calm ? 0 : 80     // The pause between the first key and the card starting to enter, which merges a run of quick keys into one appearance
    property int holdRows: 0
    property real holdRowsH: 0
    property real peakRowsH: 0
    property real holdFoot: 0
    property real holdW: 0
    property int peakRows: 0
    property real peakFoot: 0
    property real peakW: 0
    property bool layStrip: false               // layStrip becomes true only after strip has lasted long enough: it governs geometry only; the content still hides immediately per strip
    readonly property real footRaw: (pageTotal > 1 || multiPinyin) && !strip ? footH + footGap : 0
    // holdRows feeds layRows, so it is only raised from applyCard(), never from the change handlers below: a handler of rowsHNow (which depends on layRows) writing it would loop.
    function noteRows() { holdRows = Math.max(holdRows, cands.length); peakRows = Math.max(peakRows, cands.length) }
    function noteLayout() {
        holdRowsH = Math.max(holdRowsH, rowsHNow); peakRowsH = Math.max(peakRowsH, rowsHNow)
        holdExtra = Math.max(holdExtra, extraNow); peakExtra = Math.max(peakExtra, extraNow)
        holdFoot = Math.max(holdFoot, footRaw); peakFoot = Math.max(peakFoot, footRaw)
        holdW = Math.max(holdW, rawPanelW); peakW = Math.max(peakW, rawPanelW)
    }
    function resetLayout() {
        holdRows = 0; holdFoot = 0; holdW = 0; peakRows = 0; peakFoot = 0; peakW = 0; holdRowsH = 0; peakRowsH = 0; holdExtra = 0; peakExtra = 0
        layStrip = false; stripHold.stop()
    }
    onStripChanged: { if (strip) stripHold.restart(); else { stripHold.stop(); layStrip = false } }
    onRawPanelWChanged: noteLayout()
    onRowsHNowChanged: noteLayout()
    onExtraNowChanged: noteLayout()
    Timer { id: stripHold; interval: root.stripHoldMs; onTriggered: root.layStrip = true }
    Timer {
        interval: root.relaxMs; repeat: true; running: root.cardShown
        onTriggered: {
            if (root.strip && !root.layStrip) return        // Do not relax during the pause between words, so it does not shrink a bit before hiding
            root.holdRows = root.peakRows; root.holdFoot = root.peakFoot; root.holdW = root.peakW; root.holdRowsH = root.peakRowsH; root.holdExtra = root.peakExtra
            root.peakRows = root.cands.length; root.peakFoot = root.footRaw; root.peakW = root.rawPanelW; root.peakRowsH = root.rowsHNow; root.peakExtra = root.extraNow
        }
    }

    readonly property int hlRow: Math.min(Math.max(0, hlIdx), Math.max(0, cands.length - 1))
    readonly property int layRows: Math.min(maxRows, Math.max(cands.length, holdRows))
    // Height taken by candidate rows: rows present use their own height (wrapped ones are taller); empty rows kept to hold the count are counted as one line.
    readonly property real rowsHNow: layRows > 0 ? rowTops[layRows - 1] + rowHeightOf(layRows - 1) : 0
    readonly property real rowsH: layStrip ? rowsHNow : Math.max(rowsHNow, holdRowsH)
    // Words pending confirmation: the highlighted candidate; space appends it after the cumulative line. Shown only once the cumulative line has text (the first word has its own row).
    readonly property string pendingText: (acc.length > 0 && !strip && pickIdx < 0 && cands.length > 0) ? cands[hlRow] : ""
    readonly property real accVpH: acc.length > 0 ? accLineH * Math.min(Math.max(accText.lineCount, 1), accMaxLines) : 0
    property real accBlock: acc.length > 0 ? accVpH + (layStrip ? 0 : accGap) : 0
    Behavior on accBlock { enabled: root.cardShown && !root.calm; NumberAnimation { duration: root.dur(240); easing.type: Easing.OutCubic } }
    readonly property real preBlock: layStrip ? 0 : preH + (layRows > 0 ? gap + rowsH : 0)
    readonly property real footTop: pad + accBlock + preBlock
    readonly property real preW: preRow.width + 30
    readonly property real accW: acc.length > 0 ? accMeasure.implicitWidth + 24 : 0
    // In compact mode the engine strip fills one row (fixed width: when the highlight or names move, the card does not stretch or shrink)
    readonly property real footW: multiPinyin && !strip ? (chipsCompact ? cardMaxW - pad * 2 : chipsFullSum + 24 + pageReserve) : 0
    readonly property real rawPanelW: Math.min(cardMaxW, Math.max(240, Math.max(maxRowW, preW, accW, footW) + pad * 2))
    readonly property real panelW: Math.min(cardMaxW, Math.max(rawPanelW, layStrip ? 0 : holdW))
    readonly property real panelH: footTop + pad + (layStrip ? 0 : Math.max(footRaw, holdFoot))

    function esc(t) { return t.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;") }
    readonly property string accHtml: {
        var base = acc, tail = ""
        if (lastCommit.length > 0 && acc.endsWith(lastCommit)) { base = acc.slice(0, acc.length - lastCommit.length); tail = lastCommit }
        var out = esc(base)
        if (tail) out += '<font color="' + Qt.tint(pal.text, Qt.rgba(Qt.color(pal.fresh).r, Qt.color(pal.fresh).g, Qt.color(pal.fresh).b, fresh)) + '">' + esc(tail) + '</font>'
        if (pendingText) out += '<font color="' + pal.pending + '"><u>' + esc(pendingText) + '</u></font>'
        return out
    }
    function setWidth(i, w) {
        var a = widths.slice(); a[i] = w; widths = a
        maxRowW = Math.max.apply(null, a)
    }

    // Card width: grows at once. An animating card is narrower than its target, so the candidate rows' ellipses would briefly appear and vanish, which looks like a flicker;
    // also a spring overshoots and comes back, so every key would jitter. When narrowing, use an ease-out without overshoot; the text is already shorter than the card, so nothing gets cut off.
    onPanelWChanged: {
        widthAnim.stop()
        if (cardShown && !calm && !entering && panelW < panel.width) { widthAnim.to = panelW; widthAnim.restart() }
        else panel.width = panelW
    }
    NumberAnimation { id: widthAnim; target: panel; property: "width"; duration: root.dur(260); easing.type: Easing.OutCubic }

    ListModel { id: preModel }
    function syncPreedit(s) {
        var next = Array.from(s), cur = []
        for (var i = 0; i < preModel.count; ++i) cur.push(preModel.get(i).ch)
        var same = Math.min(cur.length, next.length), common = true
        for (var j = 0; j < same; ++j) if (cur[j] !== next[j]) { common = false; break }
        if (common && next.length === cur.length) return
        if (common && next.length > cur.length) {
            for (var a = cur.length; a < next.length; ++a) preModel.append({ ch: next[a], fresh: true })
        } else if (common) {
            preModel.remove(next.length, cur.length - next.length)
        } else {
            preModel.clear()
            for (var b = 0; b < next.length; ++b) preModel.append({ ch: next[b], fresh: false })
        }
    }

    // ---- Candidate card flow (corresponds to Taijie's update/apply/leave) ----
    // A Scene with a card: cancel any exit, swap the content; on first appearance play the entry.
    function applyCard() {
        lingerTimer.stop(); exitAnim.stop(); pickIdx = -1; lift = 0
        const opening = !cardShown
        if (opening) {
            preModel.clear(); cands = []; resetLayout(); clearLanes()
            entering = true; enterEnd.interval = 520 + enterDelayMs; enterEnd.restart()
            appear = 0; cardShown = true
        }
        syncPreedit(ui.preedit)
        const incoming = ui.candidates === "" ? [] : ui.candidates.split("\u001f")
        const thumbs = ui.thumbnails === "" ? [] : ui.thumbnails.split("\u001f")
        cands = incoming
        cThumbs = thumbs.length === incoming.length ? thumbs : []
        hlIdx = ui.highlight; pageNo = ui.pageIndex + 1; pageTotal = Math.max(1, ui.pageCount)
        pPref = ui.pinyinPreferred
        noteLanes()
        strip = ui.preedit === "" && cands.length === 0 && ui.runText !== ""
        if (ui.picked >= 0) pickIdx = ui.picked
        // The cumulative line grew and still starts with the old text: the new segment was just committed, so tint it with the accent color and let it fall back.
        var next = ui.runText
        if (next.length > acc.length && next.indexOf(acc) === 0) {
            lastCommit = next.slice(acc.length)
            if (calm) fresh = 0; else freshAnim.restart()
        } else if (next.length === 0) {
            lastCommit = ""; freshAnim.stop(); fresh = 0
        }
        acc = next
        noteRows(); noteLayout()
        if (calm) { enterAnim.stop(); appear = 1 }
        else if (opening) enterDelay.restart()          // First key: pause a beat before entering, so a run of quick keys appears only once
        else if (appear < 0.999 && !enterDelay.running) enterAnim.restart()   // Already settled: typing does not replay the entry; if an exit was interrupted halfway, come back at once
    }
    // A Scene without a card: leave using the exit method.
    function cardGone() {
        if (!cardShown) return
        if (ui.exitImmediate) { closeNow(); return }
        if (exitAnim.running) return
        if (lingerTimer.running) return
        leaveConfirmed = acc.length > 0
        if (acc.length > 0) { cands = []; cThumbs = []; hlIdx = 0; pageNo = 1; pageTotal = 1; pickIdx = -1; preModel.clear(); clearLanes(); strip = true; lingerTimer.interval = 1500 }
        else lingerTimer.interval = 480      // Cancel or single-character commit: pause one beat longer so the next key can catch it
        lingerTimer.restart()
    }
    function exitNow(confirmed) {
        if (!cardShown) return
        enterDelay.stop(); enterAnim.stop()
        exitLift.to = confirmed ? -10 : 6
        exitAnim.duration = dur(confirmed ? 260 : 200)
        exitAnim.restart()
    }
    function closeNow() {
        lingerTimer.stop(); enterDelay.stop(); enterAnim.stop(); exitAnim.stop(); widthAnim.stop()
        resetLayout()
        acc = ""; lastCommit = ""; strip = false; freshAnim.stop(); fresh = 0
        cands = []; cThumbs = []; pickIdx = -1; lift = 0; appear = 0; preModel.clear(); clearLanes()
        cardShown = false
        panel.width = panelW
    }

    Timer { id: enterEnd; interval: 520; onTriggered: root.entering = false }
    Timer { id: lingerTimer; onTriggered: root.exitNow(root.leaveConfirmed) }
    Timer { id: enterDelay; interval: root.enterDelayMs; onTriggered: if (root.cardShown && root.appear < 0.999) enterAnim.restart() }
    NumberAnimation { id: freshAnim; target: root; property: "fresh"; from: 1; to: 0; duration: root.dur(900); easing.type: Easing.OutCubic }
    SpringAnimation { id: enterAnim; target: root; property: "appear"; to: 1; spring: 3.2; damping: 0.3; epsilon: 0.002; modulus: 0 }
    ParallelAnimation {
        id: exitAnim
        property int duration: 200
        NumberAnimation { target: root; property: "appear"; to: 0; duration: exitAnim.duration; easing.type: Easing.InCubic }
        NumberAnimation { id: exitLift; target: root; property: "lift"; to: 0; duration: exitAnim.duration; easing.type: Easing.OutCubic }
        onStopped: if (root.appear <= 0.001) root.closeNow()
    }

    // ---- Voice capsule ----
    // The voice panel follows the theme like the candidate card: `ink` is its surface, `paper` its text.
    readonly property color ink: pal.surface
    readonly property color paper: pal.text
    readonly property color vmute: pal.mute
    readonly property color live: pal.fresh         // The accent, pushed to read on the surface: recording dot and halo
    readonly property color good: legible("#6ee0a0")
    readonly property color warn: legible("#ffc266")       // Draft characters replaced during verification
    function wash(a) { return Qt.rgba(paper.r, paper.g, paper.b, a) }      // Faint layer over the surface, light or dark
    function luminance(c) {
        function lin(v) { return v <= 0.04045 ? v / 12.92 : Math.pow((v + 0.055) / 1.055, 2.4) }
        return 0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b)
    }
    // Status and engine colors are picked for a dark surface; on a light one they are darkened until they read (4.5 : 1).
    function legible(color) {
        var c = Qt.color(color)
        if (pal.dark) return c
        var s = luminance(ink) + 0.05
        for (var i = 0; i < 20 && s / (luminance(c) + 0.05) < 4.5; ++i) c = Qt.darker(c, 1.1)
        return c
    }
    // JSON from the bridge, with the engine colors made legible (Qt's JSON.parse ignores a reviver, so walk the result)
    function parseThemed(s) { return themed(JSON.parse(s)) }
    function themed(v) {
        if (v === null || typeof v !== "object") return v
        for (var key in v) {
            if (key === "color") v[key] = "" + legible(v[key])
            else if (key === "colors") v[key] = v[key].map(function (c) { return "" + legible(c) })
            else themed(v[key])
        }
        return v
    }

    property bool voiceShown: false
    property string vPhase: "idle"              // idle | listen | release | verify | done | fail
    property string heard: ""
    property string failLabel: "没听清"
    property real vAppear: 0
    property real energy: 0                     // Kicked to 1 when the recognized text updates, then decays
    property real t: 0                          // Seconds; drives the bars
    property real shake: 0
    property real checkProgress: 0
    readonly property int sizeIdx: Math.max(0, Math.min(3, ui.voiceSize))
    // Voice panel position: as chosen in settings (1 upper-middle, 2 middle, 3 lower-middle, 0 = not chosen); if not chosen, use the frontend Appearance fallback position.
    readonly property int voicePlace: ui.voicePosition !== 0 ? ui.voicePosition : ui.fallbackPosition
    readonly property bool big: sizeIdx > 0
    readonly property real txtPx: [15, 22, 30, 30][sizeIdx]
    readonly property int maxLines: [1, 3, 6, 6][sizeIdx]
    readonly property real lineH: Math.round(txtPx * 1.45)
    // Extra large (level 3) is 70% of the screen's width; the other levels are fixed widths that only shrink on a narrow screen.
    readonly property real xlargeW: Math.round(Screen.width * 0.7)
    readonly property real cardW: sizeIdx === 3 ? xlargeW : Math.min([0, 560, 820][sizeIdx], Math.max(Screen.width, 480) - 64)
    readonly property real cardPad: 24
    readonly property real headH: 52
    readonly property real cardFoot: 22
    readonly property real vpad: 24             // Margin around the voice window reserved for the shadow
    readonly property bool recording: vPhase === "listen" && !standby && !paused
    readonly property bool working: vPhase === "release" && !paused
    readonly property bool finished: vPhase === "done"
    // Verification: the draft spoken is compared with the engine's final text. segs: [["eq"|"chg", draft part, final part], ...]. vp goes from 0 to 1:
    //   0 to sweepEnd  a beam of light sweeps over the draft (fills the whole run when nothing changed)
    //   to 0.62        the changed draft characters turn amber and get a strikethrough
    //   0.62 to 1      replaced by the final text; new characters first turn green and then fall back to the text color
    property var segs: []
    property int changes: 0
    property string finalText: ""
    property bool verified: false               // This text on screen has been verified
    property real vp: 0
    readonly property bool verifying: vPhase === "verify"
    readonly property real sweepEnd: changes > 0 ? 0.28 : 1
    readonly property real sweepP: Math.min(1, vp / sweepEnd)
    readonly property bool swapped: changes > 0 && vp >= 0.62
    readonly property string verdict: changes > 0 ? "已校正 " + changes + " 处" : "已校验"
    readonly property int vdur: calm ? (changes > 0 ? 900 : 300) : dur(changes > 0 ? 1100 : 420)
    // Continuous recording (decision 0078): standing by and paused draw their own picture instead of the recording dot and bars.
    readonly property int dictation: ui.voiceDictation
    readonly property bool standby: dictation === 1 && vPhase === "listen"
    readonly property bool paused: dictation === 4 && (vPhase === "listen" || vPhase === "release")
    // Silence countdown (decision 0079): the frontend says what is left, the ring around the dot runs down by itself; the last stretch turns amber and counts seconds.
    readonly property bool idleCounting: dictation === 1 && ui.voiceIdleTotal > 0 && ui.voiceIdleLeft > 0
    property real idleLeft: 0                   // Milliseconds
    property real idleIn: 0                     // 0 to 1: the ring draws itself in when the countdown starts over
    readonly property int idleSecs: Math.ceil(idleLeft / 1000)
    readonly property bool ending: idleCounting && idleLeft <= Math.min(10000, ui.voiceIdleTotal / 3)
    function startIdle() {
        idleAnim.stop()
        idleLeft = ui.voiceIdleLeft
        if (ui.voiceIdleLeft <= 0) return
        idleAnim.from = ui.voiceIdleLeft
        idleAnim.duration = ui.voiceIdleLeft      // Real time, so not scaled by the motion factor
        idleAnim.start()
    }
    onIdleCountingChanged: { idleInAnim.stop(); if (idleCounting) { if (calm) idleIn = 1; else idleInAnim.restart() } }
    readonly property string stateLabel: paused ? "密码框，已暂停" : standby ? (ending ? idleSecs + " 秒后结束" : "待命中") : vPhase === "listen" ? "聆听中" : vPhase === "release" ? "识别中"
                                         : vPhase === "verify" ? (swapped ? verdict : "校验中")
                                         : vPhase === "done" ? (verified ? verdict : "已输入") : vPhase === "fail" ? failLabel : ""
    // The card is still open when the result is announced, so people can read the corrected text; the small capsule returns to its label
    readonly property bool showText: heard.length > 0 && (vPhase === "listen" || vPhase === "release" || vPhase === "verify" || (vPhase === "done" && verified && big))
    readonly property bool bigText: big && showText
    readonly property string shownPlain: verifying && swapped ? finalText : heard
    readonly property string labelText: showText && !big ? shownPlain : stateLabel
    function tint(c, f) { return Qt.rgba(paper.r + (c.r - paper.r) * f, paper.g + (c.g - paper.g) * f, paper.b + (c.b - paper.b) * f, 1) }
    // Text for the current verification stage (styled text)
    readonly property string verifyHtml: {
        if (!verifying) return ""
        var out = "", p = vp
        var struck = Math.min(1, Math.max(0, (p - sweepEnd) / 0.08))                  // Amber fades in
        var glow = Math.pow(1 - Math.min(1, Math.max(0, (p - 0.62) / 0.38)), 2)       // Green falls back to the text color
        for (var i = 0; i < segs.length; ++i) {
            var sg = segs[i]
            if (sg[0] === "eq") { out += esc(sg[2]); continue }
            if (changes > 0 && p >= 0.62) {
                if (sg[2].length) out += '<font color="' + tint(good, glow) + '">' + esc(sg[2]) + '</font>'
            } else if (changes > 0 && p >= sweepEnd) {
                if (sg[1].length) out += '<font color="' + tint(warn, struck) + '"><s>' + esc(sg[1]) + '</s></font>'
            } else out += esc(sg[1])
        }
        return out
    }
    readonly property int barCount: 7
    readonly property real barsW: barCount * 3 + (barCount - 1) * 4
    property real barsShown: (recording || working) ? 1 : 0
    Behavior on barsShown { NumberAnimation { duration: root.dur(220); easing.type: Easing.OutCubic } }
    TextMetrics { id: tm; font: label.font; text: root.labelText }
    readonly property real labelW: Math.min(Math.max(tm.advanceWidth, 46), 400)
    readonly property real capsuleW: 20 + 20 + 12 + (barsW + 14) * barsShown + labelW + 20
    readonly property real capW: bigText ? cardW : capsuleW
    readonly property int shownLines: Math.min(Math.max(ttext.lineCount, 1), maxLines)
    readonly property real vpH: lineH * shownLines
    readonly property real capH: bigText ? headH - 4 + vpH + cardFoot : headH
    // The window is sized to "the largest this tier gets", and the capsule grows inside it.
    readonly property real voiceBoxW: big ? cardW : 560
    readonly property real voiceBoxH: big ? headH - 4 + lineH * maxLines + cardFoot : headH

    function showVoice() {
        holdTimer.stop(); vExit.stop()
        if (!voiceShown) { vAppear = 0; voiceShown = true }
        vEnter.stop()
        if (calm) vAppear = 1; else vEnter.restart()
    }
    function kick() { energyAnim.stop(); energy = 1; energyAnim.restart() }
    function resetVerify() { verifyAnim.stop(); verified = false; segs = []; changes = 0; vp = 0; finalText = "" }
    function startVerify() {
        var d = []
        try { d = JSON.parse(ui.voiceVerify) } catch (e) { d = [] }
        holdTimer.stop(); vExit.stop()
        if (!voiceShown) { vAppear = 0; voiceShown = true }
        if (calm) vAppear = 1; else if (vAppear < 1) vEnter.restart()
        var n = 0
        for (var i = 0; i < d.length; ++i) if (d[i][0] === "chg") ++n
        segs = d; changes = n; finalText = ui.voiceFinal; verified = true
        vp = 0; vPhase = "verify"
        verifyAnim.restart()
    }
    function finishVerify() {
        heard = finalText                      // The card now shows the corrected text
        vPhase = "done"; checkAnim.restart(); burst.restart()
        holdTimer.interval = dur(changes > 0 ? 1300 : 800); holdTimer.restart()
    }
    function applyVoice() {
        var phase = ui.voicePhase
        if (phase === 3 && ui.voiceOutcome === 3) { closeVoiceOrExit(true); return }   // Cancel: leave at once, without showing text
        if (phase === 1 || phase === 2) {
            if (vPhase === "verify" || vPhase === "done") resetVerify()
            vPhase = phase === 1 ? "listen" : "release"
            if (ui.voiceDraft !== heard) { heard = ui.voiceDraft; kick() }
            showVoice()
        } else if (phase === 3) {
            if (ui.voiceOutcome === 1) {
                if (vPhase === "verify" || vPhase === "done") return      // Already verifying or already done: do not replay
                if (ui.voiceVerify !== "" && heard.length > 0) { startVerify(); return }
                {
                    vPhase = "done"
                    if (ui.voiceFinal !== "") heard = ui.voiceFinal
                    showVoice()
                    checkAnim.restart(); burst.restart()
                    holdTimer.interval = dur(900); holdTimer.restart()
                }
            } else if (vPhase !== "fail") {
                failLabel = ui.voiceOutcome === 4 ? "识别失败" : "没听清"
                vPhase = "fail"
                showVoice()
                shakeAnim.restart()
                holdTimer.interval = dur(1100); holdTimer.restart()
            }
        }
    }
    // The voice panel has disappeared from the Scene: completed and failed notices stay a while (managed by a timer), the rest leave.
    function voiceGone() {
        if (!voiceShown) return
        if (ui.exitImmediate) { closeVoice(); return }
        if (vPhase === "verify") return                       // The verification animation finishes by itself (finishVerify starts the hold timer)
        if ((vPhase === "done" || vPhase === "fail") && holdTimer.running) return
        leaveVoice()
    }
    function closeVoiceOrExit(immediate) { if (immediate) closeVoice(); else leaveVoice() }
    function leaveVoice() {
        holdTimer.stop()
        if (!voiceShown) return
        if (vExit.running) return
        vEnter.stop(); vExit.restart()
    }
    function closeVoice() {
        holdTimer.stop(); vEnter.stop(); vExit.stop()
        resetVerify()
        vAppear = 0; voiceShown = false; vPhase = "idle"; heard = ""; checkProgress = 0
    }

    Timer { id: holdTimer; onTriggered: root.leaveVoice() }
    NumberAnimation { id: idleAnim; target: root; property: "idleLeft"; to: 0 }
    NumberAnimation { id: idleInAnim; target: root; property: "idleIn"; from: 0; to: 1; duration: root.dur(360); easing.type: Easing.OutCubic }
    NumberAnimation { id: verifyAnim; target: root; property: "vp"; from: 0; to: 1; duration: root.vdur; onFinished: root.finishVerify() }
    SpringAnimation { id: vEnter; target: root; property: "vAppear"; to: 1; spring: 3.4; damping: 0.26; epsilon: 0.002; modulus: 0 }
    NumberAnimation { id: vExit; target: root; property: "vAppear"; to: 0; duration: root.dur(220); easing.type: Easing.InCubic; onStopped: if (root.vAppear <= 0.001) root.closeVoice() }
    NumberAnimation { id: energyAnim; target: root; property: "energy"; to: 0; duration: root.dur(900); easing.type: Easing.OutCubic }
    NumberAnimation { id: shakeAnim; target: root; property: "shake"; from: 1; to: 0; duration: root.dur(520); easing.type: Easing.OutQuad }
    NumberAnimation { id: checkAnim; target: root; property: "checkProgress"; from: 0; to: 1; duration: root.dur(300); easing.type: Easing.OutCubic }
    FrameAnimation { running: root.voiceShown && !root.calm; onTriggered: root.t += frameTime }

    // ---- Window ----
    readonly property bool noticeShown: ui.noticeVisible
    // The window maps one beat late: at the moment of showing, the size and position bindings are not all updated yet, and a layer-shell surface mapped at the old size would be cut into a strip.
    property bool mapped: false
    readonly property bool wantVisible: cardShown || voiceShown || noticeShown || multiShown
    onWantVisibleChanged: Qt.callLater(function () { root.mapped = root.wantVisible })
    visible: mapped
    // While the panel eases to a smaller size the window keeps the old one (once, not frame by frame), so nothing is cut off.
    property real heldW: 0
    property real heldH: 0
    property real lastW: 0
    property real lastH: 0
    onBaseWChanged: { if ((multiShown || morphing) && !calm) { heldW = Math.max(heldW, lastW); holdRelease.restart() } lastW = baseW }
    onBaseHChanged: { if ((multiShown || morphing) && !calm) { heldH = Math.max(heldH, lastH); holdRelease.restart() } lastH = baseH }
    Timer { id: holdRelease; interval: root.dur(360); onTriggered: { root.heldW = 0; root.heldH = 0; root.morphing = false } }
    property bool morphing: false               // The choice card is shrinking into the result capsule
    width: Math.max(baseW, heldW)
    height: Math.max(baseH, heldH)
    readonly property real baseW: multiShown ? multiW + 2 * vpad : voiceShown ? voiceBoxW + 2 * vpad : (cardShown ? cardMaxW : 360) + 2 * shadowPad
    readonly property real baseH: multiShown ? multiBoxH + 2 * vpad + (noticeShown ? 72 : 0)
          : voiceShown ? voiceBoxH + 2 * vpad + (noticeShown ? 72 : 0)
          : (cardShown ? cardMaxH + (noticeShown ? 12 : 0) : 0) + (noticeShown ? 60 : 0) + 2 * shadowPad
    color: "transparent"
    // Overlay mode (0 normal window, 1 layer-shell, 2 X11): does not take focus, click-through. Exceptions: when the choice card appears, when a channel in the comparison panel already has text: the window receives mouse input so items can be clicked.
    // On X11 it also bypasses the window manager, which would otherwise add borders, focus and placement policy. The layer-shell layer and keyboard interactivity are set in the C++ shell.
    flags: Qt.FramelessWindowHint | Qt.WindowStaysOnTopHint | Qt.WindowDoesNotAcceptFocus
           | (ui.overlayMode !== 0 && !(root.multiShown && root.choiceOn) && !(root.multiShown && root.lanePickable) ? Qt.WindowTransparentForInput : 0)
           | (ui.overlayMode === 2 ? Qt.X11BypassWindowManagerHint : (ui.overlayMode === 0 || ui.overlayMode >= 3 ? Qt.Tool : 0))

    // ---- Placement ----
    // Returns the global logical coordinates of the window's top-left corner.
    //   Candidate card: with a caret, the content's left edge is 6 px left of the caret's left edge, placed below the caret, and flipped above if it does not fit;
    //             without a caret but knowing the system candidate window's position (Wayland + KWin), follow it; everything is clamped into the screen (8 px margin).
    //   Voice capsule: horizontally centered; vertically by the fallback position: upper-middle (default, 12% of the screen height from the top and at least 36 px, grows downward), middle, lower-middle (36 px from the bottom, grows upward).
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
    // The preferred screen for the voice panel (the screen preference in settings; the first connected one is chosen); null when there is no preference or none is connected.
    function preferredScreen() {
        if (ui.voiceScreens === "") return null
        const screens = Qt.application.screens
        const names = []
        for (let i = 0; i < screens.length; i++) names.push(screens[i].name)
        const i = ui.chooseScreen(names.join("\u001f"))
        return i >= 0 ? screens[i] : null
    }
    function targetPosition() {
        const screens = Qt.application.screens
        if (screens.length === 0) return Qt.point(40, 40)
        const edge = 8
        if (voiceShown || !cardShown) {
            const s = (voiceShown ? preferredScreen() : null) || screenNamed(ui.outputName) || screenNamed(ui.popupOutput) || screens[0]
            const x = s.virtualX + (s.width - width) / 2
            let y
            if (root.voicePlace === 2) y = s.virtualY + (s.height - height) / 2
            else if (root.voicePlace === 3) y = s.virtualY + s.height - 36 + vpad - height
            else y = s.virtualY + Math.max(36, s.height * 0.12) - vpad
            return Qt.point(Math.round(x), Math.round(y))
        }
        const p = livePlan
        return Qt.point(Math.round(p.x) - shadowPad, Math.round(p.y) - shadowPad)
    }
    // Candidate card placement: returns the global coordinates of the card's top-left corner (excluding the shadow margin), and whether the card is above the caret.
    // The window is opened at the card's maximum height, so placement looks only at cardMaxH, not at the current number of rows:
    //   - The flip decision does not jitter with the candidate count or preedit length (otherwise near the bottom edge of the screen it could jump above and below the caret on every key);
    //   - When the card is above the caret, it sticks to the window's bottom edge (panel.y computes it from the animating height); the window itself does not move, only the card grows or shrinks inside it.
    readonly property var livePlan: livePlanCalc()
    function livePlanCalc() {
        const screens = Qt.application.screens
        if (screens.length === 0) return { x: 40, y: 40, above: false }
        const edge = 8
        const cw = panelW
        const ch = cardMaxH
        let px, py, s, above = false
        if (ui.caretKnown) {
            s = screenNamed(ui.outputName) || screenAt(ui.caretX, ui.caretY) || screens[0]
            px = ui.caretX
            py = ui.caretY + ui.caretH + 6
            if (py + ch > s.virtualY + s.height - edge) { py = ui.caretY - 6 - ch; above = true }
        } else if (ui.popupKnown) {
            // KWin places the system candidate window below the caret; when there is no room below, above. The card is taller than the candidate window (cumulative line, footer),
            // so try the side KWin chose first, then the other side if it does not fit (the caret height is not reported, so estimate 24), and finally clamp into the screen.
            s = screenNamed(ui.popupOutput) || screenAt(ui.popupX, ui.popupY) || screens[0]
            const popupBottom = ui.popupY + ui.popupH
            const flipped = popupBottom > s.virtualY + s.height - 56
            const estCaretH = 24
            const belowY = flipped ? popupBottom + estCaretH + 6 : ui.popupY + 6
            const aboveY = flipped ? popupBottom - ch - 6 : ui.popupY - estCaretH - ch - 6
            const fits = function (y) { return y >= s.virtualY + edge && y + ch <= s.virtualY + s.height - edge }
            above = flipped
            if (!fits(above ? aboveY : belowY) && fits(above ? belowY : aboveY)) above = !above
            px = ui.popupX
            py = above ? aboveY : belowY
        } else {
            s = screenNamed(ui.outputName) || screens[0]
            px = s.virtualX + (s.width - cw) / 2
            py = s.virtualY + s.height * 0.75 - ch / 2
        }
        // The content's left edge is 6 px left of the caret's left edge (only when there is a caret or candidate window position), clamped into the screen.
        if (ui.caretKnown || ui.popupKnown) px -= 6
        px = clamp(px, s.virtualX + edge, s.virtualX + s.width - cw - edge)
        py = clamp(py, s.virtualY + edge, s.virtualY + s.height - ch - edge)
        return { x: px, y: py, above: above }
    }
    readonly property bool placeAbove: cardShown && !voiceShown && livePlan.above
    readonly property point target: targetPosition()
    // The window slides when the caret moves (no sliding on entry or with reduced motion); the voice capsule does not slide.
    // Assign instead of binding: a binding stops following once an animation or assignment interrupts it, so write the value explicitly each time the target changes.
    property real wx: 0
    property real wy: 0
    // No sliding when changing screens: the intermediate positions would cross the screen boundary repeatedly, and layer-shell has to hide the surface and switch the output each time, so the final position would be lost.
    property bool slideOk: true
    function sameScreen(a, b) {
        const sa = screenAt(a.x + 1, a.y + 1), sb = screenAt(b.x + 1, b.y + 1)
        return sa !== null && sb !== null && sa.name === sb.name
    }
    Behavior on wx { enabled: root.visible && root.slideOk && !root.calm && !root.entering && !root.voiceShown; NumberAnimation { duration: 150; easing.type: Easing.OutExpo } }
    Behavior on wy { enabled: root.visible && root.slideOk && !root.calm && !root.entering && !root.voiceShown; NumberAnimation { duration: 150; easing.type: Easing.OutExpo } }
    onTargetChanged: { slideOk = sameScreen(Qt.point(wx, wy), target); wx = target.x; wy = target.y }
    // x and y always change together: merge them into one placeWindow, otherwise there would be an intermediate position with "new x, old y",
    // which may fall on another screen; layer-shell would switch the output first, and the real position would be overwritten.
    function place() { if (visible) ui.placeWindow(Math.round(wx), Math.round(wy)) }
    onWxChanged: Qt.callLater(place)
    onWyChanged: Qt.callLater(place)
    onVisibleChanged: if (visible) { wx = target.x; wy = target.y; place() }

    UiBridge {
        id: ui
        Component.onCompleted: {
            start()
            if (listScreens) {
                const screens = Qt.application.screens
                for (let i = 0; i < screens.length; i++)
                    printScreen(i + 1, screens[i].name, screens[i].width, screens[i].height, i === 0)
                Qt.quit()
            }
        }
    }

    Connections {
        target: ui
        function onVoiceIdleLeftChanged() { root.startIdle() }
        function onSceneSeqChanged() {
            if (ui.voiceVisible) root.applyVoice(); else root.voiceGone()
            if (root.multiWanted) root.applyMulti(); else root.leaveMulti()
            if (ui.cardVisible) root.applyCard(); else root.cardGone()
            if (ui.snapshotDir !== "" && root.wantVisible)
                snapshotTimer.restart()
        }
    }

    // Snapshot: wait for the animations to mostly settle before capturing (the voice "done" state only stays 0.9 seconds, so it cannot wait longer).
    Timer {
        id: snapshotTimer
        interval: ui.snapshotDelay
        onTriggered: {
            const seq = ui.sceneSeq
            root.contentItem.grabToImage(function (r) {
                r.saveToFile(ui.snapshotDir + "/scene-" + seq + ".png")
            })
        }
    }

    // Soft shadow: built from several stacked semi-transparent rounded rectangles. Not MultiEffect, because it needs shaders,
    // and under software rendering (remote desktop, virtual machines, no GPU) the whole content would disappear.
    component Shadow: Item {
        property real radiusOf: 16
        property real alphaEach: 0.05
        property int layers: 5          // Layer count and per-layer outset in pixels: the voice panel uses more, thinner layers, so the edge falls off more softly
        property real step: 2
        anchors.fill: parent
        z: -1
        Repeater {
            model: parent.layers
            Rectangle {
                anchors.fill: parent
                anchors.margins: -(index + 1) * parent.step
                anchors.topMargin: -(index + 1) * parent.step + 3
                radius: parent.radiusOf + (index + 1) * parent.step
                color: "black"
                opacity: parent.alphaEach
            }
        }
    }

    // ================= Candidate card =================
    Rectangle {
        id: panel
        visible: root.cardShown && !root.voiceShown
        x: root.shadowPad
        y: root.shadowPad + (root.placeAbove ? root.cardMaxH - height : 0) + (1 - root.appear) * 14 + root.lift
        width: root.panelW          // Initial binding; afterwards onPanelWChanged takes over (widening applies at once, narrowing eases)
        height: root.panelH
        radius: 16
        color: root.pal.surface
        border.color: Qt.alpha(root.pal.mute, 0.28)
        opacity: Math.min(1, root.appear * 2.2)
        scale: 0.95 + 0.05 * Math.min(root.appear, 1.04)
        transformOrigin: Item.Top
        Accessible.role: Accessible.List
        Accessible.name: "拼说候选"
        Accessible.description: root.acc + (root.laneSummary !== "" ? " " + root.laneSummary : "")

        Behavior on height { enabled: root.cardShown && !root.calm && !root.entering; NumberAnimation { duration: root.dur(260); easing.type: Easing.OutCubic } }

        Shadow { radiusOf: 16; alphaEach: root.pal.dark ? 0.1 : 0.05 }

        // Cumulative line: text committed in this round, then the highlighted candidate with an underline (the part not yet confirmed); when there are more than 2 lines, the oldest one scrolls up and out
        Item {
            id: accView
            x: root.pad + 12
            y: root.pad
            width: Math.max(0, panel.width - root.pad * 2 - 24)
            height: root.accVpH
            clip: true
            visible: root.acc.length > 0
            Text {
                id: accText
                width: root.panelW - root.pad * 2 - 24
                y: Math.min(0, accView.height - height)
                text: root.accHtml
                textFormat: Text.StyledText
                wrapMode: Text.Wrap
                font.family: root.pal.family
                font.pixelSize: Math.round(root.fs)
                color: root.pal.text
                lineHeightMode: Text.FixedHeight
                lineHeight: root.accLineH
                Behavior on y { enabled: root.cardShown && !root.calm; NumberAnimation { duration: root.dur(160); easing.type: Easing.OutCubic } }
            }
        }
        Text {   // Measure the single-line width of the cumulative line: the card takes the width the cumulative line needs, capped
            id: accMeasure
            visible: false
            text: root.acc + root.pendingText
            font.family: root.pal.family
            font.pixelSize: Math.round(root.fs)
        }
        Text {   // Measure the widths of the "空格" and "优选" labels: with multiple backends every row reserves room for them, so the dot columns line up
            id: spaceMeasure
            visible: false
            text: "空格"
            font.family: root.pal.family
            font.pixelSize: Math.round(root.fs * 0.55)
            font.weight: Font.Medium
            font.letterSpacing: 0.6
        }
        Text {
            id: prefMeasure
            visible: false
            text: root.prefLabel
            font.family: root.pal.family
            font.pixelSize: Math.round(root.fs * 0.52)
            font.weight: Font.Medium
        }
        Rectangle {   // Above this line is the cumulative line; below is what is being typed
            x: root.pad + 12
            y: root.pad + root.accVpH + root.accGap / 2 - 0.5
            width: panel.width - (root.pad + 12) * 2
            height: 1
            color: Qt.alpha(root.pal.mute, 0.3)
            visible: root.acc.length > 0 && !root.strip
        }

        // Preedit letters: each new letter rises from below, first tinted with the accent color and then falling back to the text color
        Item {
            x: root.pad + 12
            y: root.pad + root.accBlock
            height: root.preH
            visible: !root.strip
            Row {
                id: preRow
                height: parent.height
                Repeater {
                    model: preModel
                    delegate: Text {
                        id: lt
                        required property string ch
                        required property bool fresh
                        text: ch
                        font.family: root.pal.family
                        font.pixelSize: Math.round(root.fs * 0.8)
                        font.letterSpacing: 0.4
                        color: root.pal.text
                        anchors.verticalCenter: parent.verticalCenter
                        verticalAlignment: Text.AlignVCenter
                        opacity: fresh && !root.calm ? 0 : 1
                        transform: Translate { id: tr; y: lt.fresh && !root.calm ? 5 : 0 }
                        Component.onCompleted: { if (lt.fresh && !root.calm) pop.start() }
                        ParallelAnimation {
                            id: pop
                            NumberAnimation { target: lt; property: "opacity"; to: 1; duration: 140; easing.type: Easing.OutCubic }
                            NumberAnimation { target: tr; property: "y"; to: 0; duration: 260; easing.type: Easing.OutExpo }
                            SequentialAnimation {
                                ScriptAction { script: lt.color = root.pal.fresh }
                                ColorAnimation { target: lt; property: "color"; to: root.pal.text; duration: 420; easing.type: Easing.OutCubic }
                            }
                        }
                    }
                }
            }
            Rectangle {   // Caret: breathing blink
                x: preRow.width + 2
                width: 2; height: Math.round(root.fs * 0.8) + 2
                radius: 1
                color: root.pal.accent
                anchors.verticalCenter: parent.verticalCenter
                SequentialAnimation on opacity {
                    running: root.cardShown && !root.calm
                    loops: Animation.Infinite
                    NumberAnimation { to: 0.15; duration: 700; easing.type: Easing.InOutSine }
                    NumberAnimation { to: 1; duration: 700; easing.type: Easing.InOutSine }
                }
            }
        }

        // Highlight block: one block that moves between rows, so the movement is animated while the rows below stay still
        Rectangle {
            id: hlBox
            objectName: "hlBox"
            x: root.pad
            y: root.pad + root.accBlock + root.preH + root.gap + root.rowTops[root.hlRow]
            width: parent.width - root.pad * 2
            height: root.rowHeightOf(root.hlRow)
            radius: 11
            color: root.pal.hl
            visible: root.cands.length > 0 && root.pickIdx < 0
            Behavior on y { enabled: root.cardShown && !root.calm && !root.entering; SpringAnimation { spring: 4.4; damping: 0.4; epsilon: 0.4 } }
            Behavior on color { ColorAnimation { duration: root.dur(100) } }
        }

        // Candidate rows: five permanent rows; changed candidates are replaced in place
        Repeater {
            model: root.maxRows
            delegate: Item {
                id: row
                required property int index
                readonly property bool active: index < root.cands.length
                readonly property string label: active ? root.cands[index] : ""
                readonly property string thumb: active && index < root.cThumbs.length ? root.cThumbs[index] : ""
                readonly property real thumbSize: Math.round(root.rowH - 8)
                readonly property bool hasThumb: thumb !== "" && thumbImg.status !== Image.Error
                readonly property real thumbReserve: hasThumb ? thumbSize + 6 : 0
                readonly property bool hl: index === root.hlRow
                readonly property bool picked: root.pickIdx === index
                // Multi-backend: on the right, in order, the "优选" label (only the first item of the first page), the dot matrix, and the position of the "空格" label (reserved on every row, so the matrix columns line up)
                readonly property bool multi: root.hasSrc
                // When the candidate text is very long, the trailing controls give way in the order "优选 label → dot matrix → 空格 label", returning the width to the text.
                // The decision uses the card's maximum row width (a fixed value), not the current card width: the card width is animating, and using it would make the controls flicker with the animation.
                readonly property real availW: root.cardMaxW - root.pad * 2
                readonly property real natW: Math.ceil(nat.advanceWidth)                          // Width of the text laid out on one line
                readonly property real coreW: 12 + 24 + 10 + thumbReserve + natW + 14             // Number badge, optional thumbnail, text and the margins on both sides
                readonly property bool wrapped: coreW > availW                                      // Even with all controls gone the row does not fit: wrap
                readonly property real wrapW: availW - 12 - 24 - 10 - thumbReserve - 14           // Text width when wrapped (a fixed value; does not re-layout with the card width animation)
                readonly property real txtW: wrapped ? wrapW : Math.max(0, (matrixShown ? matrixX - 6 - (prefShown ? root.prefW + 8 : 0) : width - 14 - capReserve) - 46 - thumbReserve)
                readonly property int lines: root.rowAlloc[index]
                readonly property real capFullW: multi ? 12 + root.spaceCapW : (hl ? 12 + spaceCap.width : 0)
                readonly property real matFullW: multi ? root.matrixW + 4 + 6 : 0
                readonly property bool capShown: capFullW > 0 && coreW + capFullW <= availW        // However long the text, the "空格" hint also gives way
                readonly property bool matrixShown: multi && capShown && coreW + capFullW + matFullW <= availW
                readonly property bool prefShown: showPref && matrixShown && coreW + capFullW + matFullW + root.prefW + 8 <= availW
                readonly property bool showPref: multi && index === 0 && root.pPref !== 0
                readonly property real capReserve: capShown ? capFullW : 0
                readonly property real matrixX: width - capReserve - root.matrixW - (matrixShown ? 4 : 0)
                readonly property bool unanimous: multi && root.activeLanes >= 2 && root.cSrc.length > index && root.cSrc[index].ids.length >= root.activeLanes
                readonly property real want: coreW + capReserve + (matrixShown ? matFullW : 0) + (prefShown ? root.prefW + 8 : 0)
                property real enter: 1

                x: root.pad
                y: root.pad + root.accBlock + root.preH + root.gap + root.rowTops[index]
                width: panel.width - root.pad * 2
                height: root.rowH + (lines - 1) * root.candLineH
                visible: active
                opacity: root.pickIdx >= 0 && !picked ? 0.22 : 1
                Behavior on opacity { NumberAnimation { duration: root.dur(120); easing.type: Easing.OutCubic } }

                onWantChanged: root.setWidth(index, active ? want : 0)
                onActiveChanged: { root.setWidth(index, active ? want : 0); root.setRowH(index, active ? height : 0); root.setNatLines(index, active ? Math.max(1, meas.lineCount) : 1) }
                onHeightChanged: root.setRowH(index, active ? height : 0)
                TextMetrics { id: nat; font: txt.font; text: row.label }
                Text {   // Used only for measuring: same text and width, no line limit, to see how many lines it needs (invisible but laid out as usual)
                    id: meas
                    opacity: 0
                    enabled: false
                    width: row.wrapped ? row.wrapW : 100000      // A row that does not wrap needs only one line; do not measure it along with the card width animation
                    text: row.label
                    wrapMode: Text.WrapAtWordBoundaryOrAnywhere
                    font: txt.font
                    onLineCountChanged: root.setNatLines(row.index, row.active ? Math.max(1, lineCount) : 1)
                }
                // Only rows that were empty before (a new round, or the list grew) play a staggered entry; rows whose candidates merely changed are replaced in place, with no fade-out or shift:
                // On every key the text of the whole list changes, and any fade stacked on top would be one flash.
                property bool hadLabel: false
                onLabelChanged: {
                    var had = hadLabel
                    hadLabel = label !== ""
                    if (label === "") return
                    if (root.calm) { enter = 1; return }
                    enterRow.stop()
                    if (had) enter = 1
                    else { enter = 0; enterRow.restart() }
                }
                SequentialAnimation {
                    id: enterRow
                    PauseAnimation { duration: root.entering ? root.enterDelayMs + 50 + row.index * 36 : row.index * 14 }
                    NumberAnimation { target: row; property: "enter"; to: 1; duration: root.entering ? 420 : 170; easing.type: Easing.OutExpo }
                }

                Item {
                    anchors.fill: parent
                    opacity: row.enter
                    transform: Translate { y: (1 - row.enter) * (root.entering ? 12 : 5) }
                    scale: row.picked ? 1.025 : 1
                    Behavior on scale { NumberAnimation { duration: root.dur(190); easing.type: Easing.OutBack } }

                    Rectangle {   // The selected row becomes solid
                        anchors.fill: parent
                        radius: 11
                        visible: row.picked
                        color: root.pal.accent
                    }
                    Rectangle {   // Number badge: the highlighted row is a solid accent color; other rows show only the number
                        x: 12; width: 24; height: 24; radius: 8
                        y: (root.rowH - height) / 2
                        color: row.picked ? Qt.alpha(root.pal.onAccent, 0.22) : (row.hl ? root.pal.accent : "transparent")
                        Behavior on color { ColorAnimation { duration: root.dur(100) } }
                        Text {
                            anchors.centerIn: parent
                            text: row.index + 1
                            font.family: root.pal.family
                            font.pixelSize: Math.round(root.fs * 0.62)
                            font.weight: Font.Medium
                            color: (row.picked || row.hl) ? root.pal.onAccent : root.pal.mute
                        }
                    }
                    Image {   // Picture candidate thumbnail (decision 0067); falls back to plain text on load error
                        id: thumbImg
                        visible: row.hasThumb
                        x: 12 + 24 + 8
                        y: (root.rowH - row.thumbSize) / 2
                        width: row.thumbSize
                        height: row.thumbSize
                        source: row.thumb !== "" ? "file://" + row.thumb : ""
                        fillMode: Image.PreserveAspectFit
                        asynchronous: true
                        cache: true
                    }
                    Text {
                        id: txt
                        x: 12 + 24 + 10 + row.thumbReserve
                        width: row.txtW
                        y: (root.rowH - root.candLineH) / 2
                        text: row.label
                        elide: Text.ElideRight
                        wrapMode: Text.WrapAtWordBoundaryOrAnywhere
                        maximumLineCount: row.lines
                        lineHeight: root.candLineH
                        lineHeightMode: Text.FixedHeight
                        font.family: root.pal.family
                        font.pixelSize: Math.round(root.fs)
                        font.weight: row.hl ? Font.Medium : Font.Normal
                        color: row.picked ? root.pal.onAccent : (row.hl ? root.pal.hlText : root.pal.text)
                        Behavior on color { ColorAnimation { duration: root.dur(100) } }
                    }
                    Rectangle {   // Preferred: why the first item is the first item. The main engine's first item gets a neutral label; when a majority of engines disagree with the main engine's first item, the accent color is used
                        id: prefChip
                        visible: row.prefShown
                        x: txt.x + Math.min(row.natW, txt.width) + 8
                        width: root.prefW; height: 20; radius: 6
                        y: (root.rowH - height) / 2
                        readonly property bool consensus: root.pPref === 2
                        color: row.picked ? Qt.alpha(root.pal.onAccent, 0.22)
                             : consensus ? Qt.alpha(root.pal.accent, row.hl ? 0.38 : 0.2)
                             : Qt.alpha(row.hl ? root.pal.hlText : root.pal.mute, row.hl ? 0.16 : 0.16)
                        Behavior on color { ColorAnimation { duration: root.dur(160) } }
                        Text {
                            anchors.centerIn: parent
                            text: root.prefLabel
                            font.family: root.pal.family
                            font.pixelSize: Math.round(root.fs * 0.52)
                            font.weight: Font.Medium
                            color: row.picked ? root.pal.onAccent
                                 : prefChip.consensus ? (row.hl ? root.pal.hlText : root.pal.accent)
                                 : (row.hl ? root.pal.hlText : root.pal.mute)
                        }
                    }
                    Item {   // Dot matrix: one column per configured engine. Filled = it gave this candidate; hollow = it took part but did not give it; dash = it dropped out during this segment
                        id: matrix
                        visible: row.matrixShown
                        x: row.matrixX
                        width: root.matrixW; height: root.rowH
                        Rectangle {   // All participating engines gave this candidate: a faint accent-colored ring as the background
                            anchors.verticalCenter: parent.verticalCenter
                            width: parent.width; height: root.dotD + 10; radius: height / 2
                            color: Qt.alpha(row.picked ? root.pal.onAccent : root.pal.accent, row.picked ? 0.22 : (row.hl ? 0.34 : 0.16))
                            opacity: row.unanimous ? 1 : 0
                            Behavior on opacity { NumberAnimation { duration: root.dur(160); easing.type: Easing.OutCubic } }
                        }
                        Repeater {
                            model: root.pLanes.length
                            delegate: Item {
                                id: slot
                                required property int index
                                readonly property var lane: index < root.pLanes.length ? root.pLanes[index] : ({ id: "", name: "", color: "#9aa0a8", on: false })
                                readonly property bool has: root.supports(row.index, lane.id)
                                x: 6 + index * root.slotW
                                width: root.slotW; height: matrix.height
                                Rectangle {
                                    anchors.centerIn: parent
                                    width: slot.lane.on ? root.dotD : 7
                                    height: slot.lane.on ? root.dotD : 2
                                    radius: height / 2
                                    color: !slot.lane.on ? Qt.alpha(row.hl ? root.pal.hlText : root.pal.mute, 0.5)
                                         : slot.has ? root.dotTone(slot.lane.color) : "transparent"
                                    border.width: slot.lane.on && !slot.has ? 1.5 : 0
                                    border.color: Qt.alpha(row.hl ? root.pal.hlText : root.pal.mute, 0.72)
                                    scale: slot.has && row.hl ? 1.18 : 1
                                    Behavior on scale { NumberAnimation { duration: root.dur(180); easing.type: Easing.OutBack } }
                                    Behavior on color { ColorAnimation { duration: root.dur(120) } }
                                }
                            }
                        }
                    }
                    Rectangle {   // Space confirms the highlighted candidate: explained on that row
                        id: spaceCap
                        visible: row.hl && row.capShown
                        width: spaceText.implicitWidth + 14; height: 20; radius: 6
                        y: (root.rowH - height) / 2
                        x: parent.width - 12 - width
                        color: row.picked ? Qt.alpha(root.pal.onAccent, 0.22) : root.pal.capBg
                        Behavior on color { ColorAnimation { duration: root.dur(100) } }
                        Text {
                            id: spaceText
                            anchors.centerIn: parent
                            text: "空格"
                            font.family: root.pal.family
                            font.pixelSize: Math.round(root.fs * 0.55)
                            font.weight: Font.Medium
                            font.letterSpacing: 0.6
                            color: row.picked ? root.pal.onAccent : root.pal.capText
                        }
                    }
                }
            }
        }

        // Engine strip (multi-backend): one chip per lane, in the same order as the dot matrix columns. Whichever engine gave the highlighted candidate has its chip lit;
        // engines that took part but did not give it are dimmed; those that dropped out during this segment are drawn dashed and labelled "退出" (dropped out). When an engine drops out midway, its chip shakes.
        Row {
            id: chipsRow
            x: root.pad + 12
            y: root.footTop + root.footGap + (root.footH - 20) / 2
            height: 20
            spacing: root.chipGap
            visible: root.multiPinyin && !root.strip
            Repeater {
                model: root.pLanes.length
                delegate: Item {
                    id: chip
                    required property int index
                    readonly property var lane: index < root.pLanes.length ? root.pLanes[index] : ({ id: "", name: "", color: "#9aa0a8", on: false })
                    readonly property bool lit: lane.on && root.supports(root.hlRow, lane.id)
                    readonly property color tone: root.dotTone(lane.color)
                    property real shake: 0          // On dropping out, goes from 1 down to 0
                    property real pop: 1            // On rejoining, falls from 1.25 back to 1
                    readonly property bool named: index < root.chipNamed.length && root.chipNamed[index]
                    width: named ? root.chipFullW(index) : root.chipDotW
                    height: 20
                    clip: true
                    Behavior on width { enabled: root.cardShown && !root.calm; NumberAnimation { duration: root.dur(140); easing.type: Easing.OutCubic } }
                    Accessible.role: Accessible.StaticText
                    Accessible.name: lane.name + (lane.on ? (lit ? "，给出了高亮的候选" : "") : "，已退出")
                    transform: Translate { x: Math.sin(chip.shake * 26) * 4 * chip.shake }
                    scale: chip.pop
                    Connections {
                        target: root
                        function onDropSeqChanged() { if (root.dropIds.indexOf(chip.lane.id) >= 0 && !root.calm) shakeAnim.restart() }
                        function onJoinSeqChanged() { if (root.joinIds.indexOf(chip.lane.id) >= 0 && !root.calm) popAnim.restart() }
                    }
                    NumberAnimation { id: shakeAnim; target: chip; property: "shake"; from: 1; to: 0; duration: 460; easing.type: Easing.OutCubic }
                    NumberAnimation { id: popAnim; target: chip; property: "pop"; from: 1.25; to: 1; duration: 360; easing.type: Easing.OutBack }
                    Rectangle {   // A lit chip has a background tint in the engine's color; a dropped-out one has a dashed frame
                        anchors.fill: parent
                        radius: height / 2
                        color: Qt.alpha(chip.tone, chip.lit ? 0.2 : 0)
                        border.width: 1
                        border.color: chip.lane.on ? Qt.alpha(chip.tone, chip.lit ? 0.7 : 0.28) : Qt.alpha(root.pal.mute, 0.5)
                        Behavior on color { ColorAnimation { duration: root.dur(140) } }
                        Behavior on border.color { ColorAnimation { duration: root.dur(140) } }
                    }
                    Rectangle {
                        x: 8; width: root.dotD; height: root.dotD; radius: height / 2
                        anchors.verticalCenter: parent.verticalCenter
                        color: chip.lane.on ? chip.tone : "transparent"
                        border.width: chip.lane.on ? 0 : 1.5
                        border.color: Qt.alpha(root.pal.mute, 0.7)
                        opacity: !chip.lane.on || chip.lit ? 1 : 0.55     // Only the dot is faded; the text keeps its contrast
                        Behavior on opacity { NumberAnimation { duration: root.dur(140); easing.type: Easing.OutCubic } }
                    }
                    Text {
                        id: label
                        x: 8 + root.dotD + 6
                        anchors.verticalCenter: parent.verticalCenter
                        text: chip.lane.name + (chip.lane.on ? "" : " 退出")
                        font.family: root.pal.family
                        font.pixelSize: Math.round(root.fs * 0.55)
                        font.weight: chip.lit ? Font.Medium : Font.Normal
                        color: chip.lit ? root.pal.text : root.pal.mute
                        opacity: chip.named ? 1 : 0
                        Behavior on color { ColorAnimation { duration: root.dur(140) } }
                        Behavior on opacity { NumberAnimation { duration: root.dur(140); easing.type: Easing.OutCubic } }
                    }
                }
            }
        }
        // Page number, shown only when there are multiple pages
        Text {
            id: pageLabel
            visible: root.pageTotal > 1 && !root.strip
            x: panel.width - root.pad - 12 - width
            y: root.footTop + root.footGap
            height: root.footH
            verticalAlignment: Text.AlignVCenter
            text: root.pageNo + " / " + root.pageTotal
            font.family: root.pal.family
            font.pixelSize: Math.round(root.fs * 0.6)
            font.weight: Font.Medium
            color: root.pal.mute
        }
    }

    // ================= Voice capsule =================
    Rectangle {
        id: capsule
        visible: root.voiceShown && !root.multiShown
        width: root.capW
        height: root.capH
        radius: Math.min(height / 2, root.big ? 28 : 26)
        color: root.ink
        border.color: Qt.alpha(root.pal.mute, 0.28)
        // Upper-middle: sits against the top edge inside the window (below the shadow margin), grows downward; middle: centered; lower-middle: sits against the bottom edge, grows upward.
        x: (root.width - width) / 2 + Math.sin(root.shake * 28) * 7 * root.shake
        y: root.voicePlace === 2 ? (root.voiceBoxH + 2 * root.vpad - height) / 2
         : root.voicePlace === 3 ? root.voiceBoxH + root.vpad - height + (1 - Math.min(root.vAppear, 1)) * 18
         : root.vpad - (1 - Math.min(root.vAppear, 1)) * 18
        opacity: Math.min(1, root.vAppear * 1.8)
        scale: 0.7 + 0.3 * root.vAppear
        transformOrigin: root.voicePlace === 2 ? Item.Center : (root.voicePlace === 3 ? Item.Bottom : Item.Top)
        clip: true
        Accessible.role: Accessible.StaticText
        Accessible.name: "语音输入：" + root.stateLabel

        property bool snap: false               // Set while taking over the choice card's size, which must not itself animate
        // The result capsule starts as the card it replaces and draws in to its own size
        Text {                                  // What was just committed, gathering up into the result while the capsule closes on it
            id: echo
            property real t: 1
            visible: t < 1
            anchors.horizontalCenter: parent.horizontalCenter
            y: parent.height * 0.55 * (1 - t) + (root.headH - height) / 2 * t
            width: Math.min(implicitWidth, root.baseCardW - 2 * root.cardPad)
            elide: Text.ElideRight; maximumLineCount: 1
            textFormat: Text.PlainText
            color: root.paper
            font.family: root.pal.family; font.pixelSize: root.laneTxtPx
            scale: 1 - 0.35 * t
            opacity: 1 - t
            NumberAnimation on t { id: echoOut; running: false; from: 0; to: 1; duration: root.dur(340); easing.type: Easing.InCubic }
        }
        function takeOver(w, h, sentence) {
            echo.text = sentence; echoOut.restart()
            snap = true; width = w; height = h; snap = false
            width = Qt.binding(function () { return root.capW })
            height = Qt.binding(function () { return root.capH })
        }

        Behavior on width { enabled: root.voiceShown && !root.calm && !capsule.snap; SpringAnimation { spring: 4.2; damping: 0.36; epsilon: 0.4 } }
        Behavior on height { enabled: root.voiceShown && !root.calm && !capsule.snap; NumberAnimation { duration: root.dur(260); easing.type: Easing.OutCubic } }

        // Recording dot: two halo rings spread outward; while recognizing it fades and breathes; on success it is replaced by a check mark
        Item {
            id: orb
            x: 20; width: 20; height: 20
            y: (root.headH - height) / 2
            Repeater {
                model: 2
                Rectangle {
                    id: ring
                    required property int index
                    anchors.centerIn: parent
                    width: 10; height: 10; radius: 5
                    color: "transparent"
                    border.width: 1.5
                    border.color: root.live
                    opacity: 0
                    SequentialAnimation {
                        running: root.recording && root.voiceShown && !root.calm
                        loops: Animation.Infinite
                        PauseAnimation { duration: ring.index * 900 }
                        ParallelAnimation {
                            NumberAnimation { target: ring; property: "scale"; from: 1; to: 2.5; duration: 1800; easing.type: Easing.OutCubic }
                            NumberAnimation { target: ring; property: "opacity"; from: 0.6; to: 0; duration: 1800; easing.type: Easing.OutQuad }
                        }
                        onStopped: ring.opacity = 0
                    }
                }
            }
            Rectangle {
                id: core
                anchors.centerIn: parent
                width: 10; height: 10; radius: 5
                visible: !root.standby && !root.paused
                color: root.recording ? root.live : root.vPhase === "fail" ? root.vmute : root.paper
                opacity: root.finished ? 0 : (root.working || root.verifying ? 0.55 + 0.25 * Math.sin(root.t * (root.verifying ? 7 : 3.2)) : 1)
                scale: root.finished ? 0.2 : (root.recording ? 1 + 0.12 * Math.max(root.energy, ui.voiceLevel) : 1)
                Behavior on color { ColorAnimation { duration: root.dur(200) } }
                Behavior on scale { NumberAnimation { duration: root.dur(220); easing.type: Easing.OutBack } }
            }
            // Continuous recording: a thin ring stays around the dot for as long as it lasts
            Rectangle {
                anchors.centerIn: parent
                width: 24; height: 24; radius: 12
                color: "transparent"; border.width: 1; border.color: root.paper
                visible: root.dictation !== 0 && !root.finished && !root.idleCounting
                opacity: root.standby ? 0.2 + (root.calm ? 0.2 : 0.2 * (1 + Math.sin(root.t * 2))) : 0.35
            }
            IdleRing { objectName: "idleRing"; anchors.centerIn: parent }
            // Standing by: a microphone, waiting
            Item {
                objectName: "standby"
                anchors.fill: parent
                visible: root.standby
                Rectangle { x: 7; y: 2; width: 6; height: 11; radius: 3; color: root.paper }
                Item {   // The holder: the lower half of a ring under the capsule
                    x: 4; y: 9; width: 12; height: 7; clip: true
                    Rectangle { y: -5; width: 12; height: 12; radius: 6; color: "transparent"; border.width: 1.5; border.color: root.paper }
                }
                Rectangle { x: 9.25; y: 15; width: 1.5; height: 3; color: root.paper }
                Rectangle { x: 7; y: 17.5; width: 6; height: 1.5; radius: 0.75; color: root.paper }
            }
            // Paused (a password field has focus): two bars
            Item {
                anchors.fill: parent
                visible: root.paused
                Rectangle { x: 6; y: 5; width: 3; height: 10; radius: 1; color: root.vmute }
                Rectangle { x: 11; y: 5; width: 3; height: 10; radius: 1; color: root.vmute }
            }
            // Done: a check mark drawn as a stroke, plus a ring leaving the dot
            Canvas {
                id: check
                objectName: "check"
                anchors.centerIn: parent
                width: 20; height: 20
                property real progress: root.finished ? root.checkProgress : 0
                onProgressChanged: requestPaint()
                onPaint: {
                    var c = getContext("2d"); c.reset(); c.clearRect(0, 0, 20, 20)
                    if (progress <= 0) return
                    c.strokeStyle = root.good; c.lineWidth = 2.4; c.lineCap = "round"; c.lineJoin = "round"
                    var p = [[4.5, 10.5], [8.5, 14.5], [15.5, 6]]
                    var len1 = 5.66, len2 = 10.6, total = len1 + len2, d = total * progress
                    c.beginPath(); c.moveTo(p[0][0], p[0][1])
                    if (d <= len1) { var f = d / len1; c.lineTo(p[0][0] + (p[1][0] - p[0][0]) * f, p[0][1] + (p[1][1] - p[0][1]) * f) }
                    else { c.lineTo(p[1][0], p[1][1]); var g = (d - len1) / len2; c.lineTo(p[1][0] + (p[2][0] - p[1][0]) * g, p[1][1] + (p[2][1] - p[1][1]) * g) }
                    c.stroke()
                }
            }
            Rectangle {
                id: burstRing
                anchors.centerIn: parent
                width: 20; height: 20; radius: 10
                color: "transparent"; border.width: 1.5; border.color: root.good
                opacity: 0
                ParallelAnimation {
                    id: burst
                    NumberAnimation { target: burstRing; property: "scale"; from: 0.8; to: 2.6; duration: root.dur(480); easing.type: Easing.OutCubic }
                    NumberAnimation { target: burstRing; property: "opacity"; from: 0.7; to: 0; duration: root.dur(480); easing.type: Easing.OutQuad }
                }
            }
        }

        // Bars: while recording they jump with the volume (and updates to the recognized text); while recognizing, a beam of light sweeps from left to right
        Item {
            id: bars
            x: 20 + 20 + 12
            width: root.barsW * root.barsShown
            height: root.headH
            clip: true
            opacity: root.barsShown
            Repeater {
                model: root.barCount
                Rectangle {
                    id: bar
                    required property int index
                    readonly property real env: 1 - 0.38 * Math.abs(index - 3) / 3
                    readonly property real e: Math.max(0.3, root.energy, ui.voiceLevel)
                    readonly property real listenH: 5 + 17 * env * e * (0.5 + 0.5 * Math.sin(root.t * (3.0 + index * 0.37) + index * 0.9))
                    readonly property real pos: (root.t * 5.5) % (root.barCount + 3) - 1.5
                    readonly property real sweepH: 5 + 15 * Math.exp(-Math.pow(index - pos, 2) / 1.1)
                    x: index * 7
                    width: 3; radius: 1.5
                    height: root.calm ? 5 + 9 * env * (root.recording ? e : 1) : (root.recording ? listenH : sweepH)
                    anchors.verticalCenter: parent.verticalCenter
                    color: root.paper
                    opacity: root.recording ? 0.95 : 0.7
                }
            }
        }

        // Status text, or live text while speaking (the newest characters stay in view)
        Text {
            id: label
            x: 20 + 20 + 12 + (root.barsW + 14) * root.barsShown
            width: root.labelW + 2
            y: (root.headH - height) / 2
            text: root.verifying && root.showText && !root.big ? root.verifyHtml : root.labelText
            // The small capsule needs to elide from the left, so it uses styled text: it can tint but cannot draw a strikethrough (rich text can draw strikethrough but cannot elide).
            // Taijie's small capsule also takes this path; replaced draft characters here are only amber, while the card (medium, large) has the strikethrough.
            textFormat: root.verifying && root.showText && !root.big ? Text.StyledText : Text.PlainText
            elide: Text.ElideLeft
            maximumLineCount: 1
            color: root.finished ? root.good : (root.standby && root.ending) ? root.warn : (root.showText ? root.paper : root.vmute)
            font.family: root.pal.family
            font.pixelSize: 15
            font.weight: root.showText && !root.big ? Font.Normal : Font.Medium
            font.letterSpacing: root.showText && !root.big ? 0 : 0.6
            Behavior on color { ColorAnimation { duration: root.dur(180) } }
        }

        // Large tier: the text expands into the card, at most maxLines lines; earlier lines scroll up and out
        Item {
            x: root.cardPad
            y: root.headH - 4
            width: root.cardW - 2 * root.cardPad
            height: root.vpH
            clip: true
            visible: root.bigText
            Text {
                id: ttext
                width: parent.width
                y: Math.min(0, parent.height - height)
                text: root.verifying ? root.verifyHtml : root.heard
                textFormat: root.verifying ? Text.RichText : Text.PlainText
                wrapMode: Text.WrapAnywhere
                font.family: root.pal.family
                font.pixelSize: root.txtPx
                color: root.paper
                lineHeightMode: Text.FixedHeight
                lineHeight: root.lineH
                Behavior on y { enabled: !root.calm; NumberAnimation { duration: root.dur(160); easing.type: Easing.OutCubic } }
            }
        }

        // Verification: a soft beam sweeps over the draft, then the changes land (not drawn with reduced motion)
        Item {
            id: scan
            objectName: "scan"
            x: root.big ? root.cardPad : label.x
            y: root.big ? root.headH - 4 : 0
            width: root.big ? root.cardW - 2 * root.cardPad : root.labelW
            height: root.big ? root.vpH : root.headH
            clip: true
            visible: root.verifying && !root.calm && root.vp < root.sweepEnd
            Rectangle {
                width: 84; height: parent.height
                opacity: Math.min(1, root.sweepP / 0.2) * Math.min(1, (1 - root.sweepP) / 0.3)   // No hard edge appears at either end
                x: -width + (parent.width + width) * (1 - Math.pow(1 - root.sweepP, 2))
                gradient: Gradient {
                    orientation: Gradient.Horizontal
                    GradientStop { position: 0; color: Qt.rgba(root.paper.r, root.paper.g, root.paper.b, 0) }
                    GradientStop { position: 0.7; color: Qt.rgba(root.paper.r, root.paper.g, root.paper.b, 0.2) }
                    GradientStop { position: 1; color: Qt.rgba(root.paper.r, root.paper.g, root.paper.b, 0) }
                }
            }
        }
    }
    Shadow {
        anchors.fill: undefined
        x: capsule.x; y: capsule.y; width: capsule.width; height: capsule.height
        visible: root.voiceShown && !root.multiShown
        radiusOf: capsule.radius
        layers: 10; step: 2
        alphaEach: 0.035
        opacity: capsule.opacity
        scale: capsule.scale
        transformOrigin: capsule.transformOrigin
    }

    // ================= Multi-engine: one channel per engine, or the choice card when results disagree =================
    // Layout, size, colors and animation are ported from Taijie's taijie-voice-hud two-engine cards (the HUD's dualCol, RECORD_STRIP, CHOICE_QML).
    // Data comes from ui.voiceLanes (channels, JSON array), ui.voiceChoice (choice card, JSON object) and ui.voiceRecord (selection rate strip, JSON array),
    // computed on the Rust side from the Scene (view.rs). With a single engine all three are empty: this section does not appear and the capsule stays as it is. The choice card replaces the channel view.
    function parseList(s) { if (s === "") return []; try { return parseThemed(s) } catch (e) { return [] } }
    readonly property var laneList: parseList(ui.voiceLanes)
    readonly property var recordList: parseList(ui.voiceRecord)
    readonly property var choiceData: {
        if (ui.voiceChoice === "") return null
        try { return parseThemed(ui.voiceChoice) } catch (e) { return null }
    }
    readonly property bool choiceOn: choiceData !== null
    readonly property var litIds: (choiceOn && choiceData.rows.length > 0) ? choiceData.rows[clampHl(choiceData.highlight)].ids : []
    readonly property bool laneOn: !choiceOn && laneList.length >= 2
    // Fork view while recognition is still going on (decision 0088): what the lanes have so far, spliced; "看逐行" shows the lanes (and lets one be picked early)
    readonly property var liveData: {
        if (!laneOn || ui.voiceLiveForks === "") return null
        try { return parseThemed(ui.voiceLiveForks) } catch (e) { return null }
    }
    // Never falls back to the lanes by itself: before any text there is a start screen, and a tall view shows its newest end
    readonly property bool liveForkOn: laneOn && !listView
    // What the empty middle of the fork view says. Lanes that share too little (diffs null) take no part in the forks, so they are not called agreeing.
    readonly property string liveIdleText: {
        var heard = laneList.filter(laneCanPick)
        if (heard.length < 2) return "有分歧会排在这里"
        return heard.some(function (l) { return l.diffs === null }) ? "差别有点大，点“看逐行”" : "暂无分歧"
    }
    readonly property real liveBodyH: Math.min(maxBodyH, liveView.implicitHeight)
    // While recognition is still going on, when a lane in the comparison panel already has text: that lane is clickable, and clicking it selects its current text at once (the frontend turns it into SpeechChoose PICK_LANE).
    // Then the window must receive mouse input, otherwise the click would pass through to the app below, the app would reset its input box, and the whole voice utterance would be cancelled. A lane without text cannot be clicked, so when none has text it still passes through.
    function laneCanPick(l) { return l.state !== "failed" && l.state !== "no_speech" && cellsText(laneMarks(l.marks)).length > 0 }
    readonly property bool lanePickable: {
        if (!laneOn) return false
        for (var i = 0; i < laneList.length; ++i) if (laneCanPick(laneList[i])) return true
        return false
    }
    readonly property bool multiWanted: ui.voiceVisible && (choiceOn || laneOn)
    property bool multiShown: false             // The panel is still on screen (including the exit animation)
    property real mAppear: 0                    // Entry spring / exit fade
    property real mEnergy: 0                    // Kicked to 1 whenever a channel's text changes, then decays; drives the bars in the title row
    property real emph: 1                       // How bright the changed characters on the choice card get (they light up after the card appears)
    // When the majority agree, the choice card folds into one line (decision 0027): as soon as the user presses an arrow key or clicks the vote bar, it expands into the items; once expanded it does not fold back.
    property bool engaged: false
    // Fork view (decision 0088): the default whenever the texts are aligned and it fits on screen; "逐行" goes back to one row per text.
    property bool listView: false
    readonly property bool forkable: choiceOn && !!choiceData.forks && forkView.implicitHeight <= maxBodyH
    readonly property bool forkOn: forkable && !listView
    onForkOnChanged: ui.choiceForks(forkOn)     // The arrow keys go to the forks while they show
    // The pointer moving over the card stops the countdown: someone is reading it
    function holdCountdown() {
        if (!counting) return
        if (forkOn) forkView.hold()
        else ui.choiceCompose("", -1, -1, "")
    }
    readonly property bool compact: choiceOn && !forkOn && choiceData.majority === true && !engaged && choiceData.highlight === choiceData.autoIndex
    readonly property real compactBarH: compact ? 26 : 0
    property bool focusDiffs: true              // Choice card: show the surroundings of the changes first (folded), or the full text
    property var rowOverrides: ({})             // Each row's own override
    property real cdLeft: 0                     // Countdown remaining in milliseconds (the UI's own clock)
    property real cdAt: 0                       // Local time when this choice Scene was received (Date.now)
    readonly property bool counting: multiShown && choiceData !== null && choiceData.cdTotal > 0

    // ---- Sizes (per tier, Taijie's numbers) ----
    readonly property real laneTxtPx: [16, 22, 28, 28][sizeIdx]
    readonly property real laneNamePx: [13, 15, 17, 17][sizeIdx]
    readonly property real laneBadgePx: [12, 13, 14, 14][sizeIdx]
    readonly property real laneLeftW: choiceHasMerged ? [96, 112, 128, 128][sizeIdx] : [72, 84, 96, 96][sizeIdx]
    readonly property real laneLeftH: [38, 44, 50, 50][sizeIdx]
    readonly property real recordH: [44, 47, 50, 50][sizeIdx]
    readonly property real recordBlockH: (recordList.length > 0 && !compact) ? recordH + laneGap : 0
    readonly property real laneGap: 8
    readonly property real laneLineH: Math.round(laneTxtPx * 1.4)
    readonly property int laneMaxLines: laneList.length >= 4 ? 2 : [2, 3, 3, 3][sizeIdx]
    readonly property real baseCardW: sizeIdx === 3 ? xlargeW : Math.min([580, 700, 820][sizeIdx], Math.max(Screen.width, 480) - 64)
    readonly property real maxCardW: sizeIdx === 3 ? xlargeW : Math.max(baseCardW, Math.min(Math.round(Screen.width * 0.7), 1800))
    readonly property bool choiceHasMerged: {
        if (!choiceOn) return false
        for (var i = 0; i < choiceData.rows.length; ++i) if (choiceData.rows[i].ids.length > 1) return true
        return false
    }
    // The choice card takes its width from the aligned diff columns: each change sits beside the characters left around it, and the width grows from the tier width to maxCardW. Rows that do not fit switch to wrapped full text.
    property bool isLong: false                 // Text too long; no aligned columns
    property var slotLevels: []                 // Column widths for each folding level (measured by recomputeSlots; the levels are FOLD_LEVELS in diff.rs, from wide to tight)
    property var cellKinds: []                  // Per row and column: whether the changed cell is the majority (0), tied (1) or an outlier (2) among the lanes
    property var cellHues: []                   // Per row and column: the color of the changed cell's reading; lanes that read a column the same way share it
    // Reading colors, assigned per column: the reading most engines gave is amber, the next ones follow this order
    readonly property var readingHues: ["#ffc266", "#74c7ff", "#d5a6ff", "#ff8fb1", "#d8e36b", "#ff8a65"].map(function (c) { return "" + legible(c) })
    function chromeW(folded) { return 2 * cardPad + 24 + laneLeftW + 12 + (folded ? 48 : 0) }
    // Pick the first folding level that fits: each lane stays on one line and the changes line up vertically. Only if none fits is level 0 used, and then the rows fall back to wrapped full text.
    readonly property int foldLevel: {
        for (var l = 0; l < slotLevels.length; ++l)
            if (slotLevels[l].total <= maxCardW - chromeW(slotLevels[l].folded)) return l
        return 0
    }
    readonly property var slotInfo: slotLevels.length > foldLevel ? slotLevels[foldLevel] : ({ w: [], off: [], total: 0, diff: [], folded: false })
    readonly property bool hasFolded: slotInfo.folded === true   // Some row has folded away its unchanged parts
    readonly property bool aligned: choiceData !== null && choiceData.aligned && slotInfo.w.length > 0
    readonly property real alignedChromeW: 2 * cardPad + 24 + laneLeftW + 12 + (hasFolded ? 48 : 0)
    // Must not depend on multiW (multiW depends on alignedFits: a binding loop). multiW never exceeds maxCardW, so max(80, multiW - chrome, maxCardW - chrome) is max(80, maxCardW - chrome).
    readonly property bool alignedFits: aligned && slotInfo.total <= Math.max(80, maxCardW - alignedChromeW)
    readonly property real choiceBodyH: forkOn ? forkView.implicitHeight : choiceCol.implicitHeight
    readonly property real multiW: forkOn ? Math.min(maxCardW, baseCardW) : choiceOn
        ? (alignedFits ? Math.min(maxCardW, Math.max(baseCardW, Math.ceil(alignedChromeW + slotInfo.total))) : (isLong ? maxCardW : baseCardW))
        : baseCardW
    readonly property real maxBodyH: Math.max(220, Math.min(Screen.height - 2 * vpad - 24, Math.round(Screen.height * 0.78)) - headH - 48 - recordBlockH)
    readonly property real perRowMaxH: choiceOn ? Math.max(56, Math.floor((maxBodyH - (choiceData.rows.length - 1) * laneGap) / choiceData.rows.length)) : 56
    // Reading bar: the folded diff columns are only fragments, so the full sentence of the currently highlighted lane is written under the rows (not repeated for a row that is itself expanded to full text)
    readonly property int pickRow: choiceOn ? clampHl(choiceData.highlight) : 0
    readonly property bool readOn: choiceOn && !forkOn && !compact && alignedFits && hasFolded && !isRowFull(pickRow)
    readonly property real readBlockH: readOn ? readStrip.height + laneGap : 0
    readonly property real multiBoxH: choiceOn
        ? headH + recordBlockH + choiceBodyH + readBlockH + compactBarH + 8 + 40 + 8
        : headH + recordBlockH + (liveForkOn ? liveBodyH : liveCol.implicitHeight) + 18
    readonly property int readyLanes: laneOn ? countState("ready") : 0
    readonly property string laneStatusText: countState("listen") > 0 ? "聆听中" : "识别中"
    readonly property string diffLabel: {
        if (!choiceOn) return ""
        var which = choiceData.rows.length <= 2 ? "两路" : "各路"
        if (compact) return "另有 " + (choiceData.rows.length - 1) + " 种结果"
        if (!choiceData.aligned) return which + "差异较大"
        return choiceData.differences > 0 ? choiceData.differences + " 处不同" : which + "一致"
    }
    readonly property string keyLabel: { var a = []; for (var i = 1; i <= (choiceOn ? Math.max(choiceData.rows.length, 1) : 1); ++i) a.push(i); return a.join(" ") }
    // A countdown that was stopped says so, or it would only seem to have vanished
    property bool hadCountdown: false
    onCountingChanged: if (counting) hadCountdown = true
    readonly property bool countdownStopped: choiceOn && !counting && hadCountdown
    readonly property string countdownText: (counting && choiceData !== null) ? Math.ceil(cdLeft / 1000) + (compact ? " 秒后自动确认" : " 秒后自动选用" + choiceData.auto)
        : countdownStopped ? (compact ? "已暂停，按 Enter 确认" : "已暂停，按 Enter 上屏") : ""

    function countState(s) { var n = 0; for (var i = 0; i < laneList.length; ++i) if (laneList[i].state === s) ++n; return n }
    function laneBadge(s) {
        return s === "listen" ? "聆听" : s === "recognizing" ? "识别" : s === "ready" ? "就绪"
             : s === "no_speech" ? "没听清" : s === "failed" ? "不可用" : s
    }
    // Amber is reserved for "these lanes read differently", so channels still working use the paper color
    function laneBadgeColor(s) { return s === "ready" ? good : s === "listen" ? live : (s === "failed" || s === "no_speech") ? vmute : paper }
    function laneHint(s) { return s === "no_speech" ? "没听清" : s === "failed" ? "这一路暂不可用" : "…" }
    function surfaceTint(c, a) { return Qt.rgba(ink.r + (c.r - ink.r) * a, ink.g + (c.g - ink.g) * a, ink.b + (c.b - ink.b) * a, 1) }
    // Step back toward the paper color so the eye lands on the changes (Taijie's dimmed)
    function dimmed(f) { return Qt.rgba(paper.r + (ink.r - paper.r) * 0.4 * f, paper.g + (ink.g - paper.g) * 0.4 * f, paper.b + (ink.b - paper.b) * 0.4 * f, 1) }
    function cellsText(cells) { var o = ""; for (var i = 0; i < cells.length; ++i) o += cells[i][1]; return o }
    function cellsHaveDiff(cells) { for (var i = 0; i < cells.length; ++i) if (cells[i][0] === "d") return true; return false }
    // Annotation for a piece of text: marks is [["text", "s"|"d"], ...]; changed characters are amber with an underline. dim goes from 0 to 1: unchanged characters step back by that amount.
    // The choice card also passes kinds (each cell is majority 0, tied 1, or outlier 2): majority changed characters are one step paler and not underlined; outliers are the brightest,
    // and when bg is true, changed characters also get a background tint (wrapped full text has no cell backgrounds, so this makes them easy to spot).
    function diffSpan(body, e, kind, bg, hue) {
        var c = Qt.color(hue || warn)
        var css = "color:" + tint(c, e * (kind === 0 ? 0.85 : (kind === 1 ? 0.92 : 1))) + ";font-weight:" + (kind === 0 ? 500 : 600)
        if (kind !== 0) css += ";text-decoration:underline"
        if (bg && kind !== 0) css += ";background-color:" + surfaceTint(c, e * (kind === 1 ? 0.2 : 0.3))
        return '<span style="' + css + '">' + body + '</span>'
    }
    function marksToHtml(marks, e, dim, forceDim, kinds, bg, hues) {
        var out = ""
        var back = dim > 0 && (forceDim || cellsHaveDiff(marks))
        for (var i = 0; i < marks.length; ++i) {
            var m = marks[i]
            if (m[0] === "d") out += diffSpan(m[1].length ? esc(m[1]) : "&#8194;", e, (kinds && kinds[i] !== undefined) ? kinds[i] : 2, bg === true, hues ? hues[i] : undefined)
            else if (back) out += '<span style="color:' + dimmed(dim) + '">' + esc(m[1]) + '</span>'
            else out += esc(m[1])
        }
        return out
    }
    // A channel's annotation is [text, "s"|"d"], while a choice card cell is ["s"|"d", text]: normalize to the latter
    function laneHues(groups) { var o = []; for (var i = 0; i < (groups ? groups.length : 0); ++i) o.push(readingHues[groups[i] % readingHues.length]); return o }
    function laneMarks(segs) { var o = []; for (var i = 0; i < segs.length; ++i) o.push([segs[i][1], segs[i][0]]); return o }
    // A merged item spreads several engines' colors across columns: each engine takes one column, with smooth transitions between columns (Taijie's columnPos and columnColor)
    function columnPos(n0, idx) {
        var n = Math.min(n0, 5)
        if (n <= 1) return idx === 0 ? 0 : 1
        var col = Math.floor(idx / 2)
        if (col >= n) return 1
        var w = 1.0 / n
        var inset = w * 0.30
        if ((idx % 2) === 1) return col === n - 1 ? 1.0 : (col + 1) * w - inset
        return col === 0 ? 0.0 : col * w + inset
    }
    function columnColor(colors, idx, alpha) {
        var n = Math.min(colors.length, 5)
        var col = Math.min(Math.floor(idx / 2), Math.max(0, n - 1))
        return surfaceTint(Qt.color(colors[col] || "#9aa0a8"), alpha)
    }
    function namesHtml(names, colors) {
        var parts = []
        var shown = names.length > 3 ? 2 : names.length     // With ten engines saying the same sentence, the name column does not fit: the first two get "等 N 路" (N more lanes) appended
        for (var i = 0; i < shown; ++i)
            parts.push('<span style="color:' + (colors[i] || "#9aa0a8") + '">' + esc(names[i]) + '</span>')
        var out = parts.join('<span style="color:' + vmute + '"> + </span>')
        if (shown < names.length) out += '<br><span style="color:' + vmute + '">共 ' + names.length + ' 路</span>'
        return out
    }
    function isRowFull(i) { var ov = rowOverrides[i]; return ov === undefined ? !focusDiffs : !!ov }
    function toggleRowFull(i) { var f = Object.assign({}, rowOverrides); f[i] = !isRowFull(i); rowOverrides = f }
    function resetFull() { focusDiffs = true; rowOverrides = ({}); engaged = false; listView = false }
    // The user moved the highlight (off the item the Gateway picked by default): they want to see something else, so the choice card expands
    function noteEngaged() { if (choiceData !== null && choiceData.highlight !== choiceData.autoIndex) engaged = true }
    TextMetrics { id: slotTm; font.family: root.pal.family; font.pixelSize: root.laneTxtPx }
    function foldOf(row) { var f = row.folds; return (f && f.length > foldLevel) ? f[foldLevel] : row.fold }
    function rowKinds(r) { return cellKinds[r] || [] }
    function kindAt(r, c) { var k = cellKinds[r]; return (k && k[c] !== undefined) ? k[c] : 2 }
    function rowHues(r) { return cellHues[r] || [] }
    function hueAt(r, c) { var h = cellHues[r]; return Qt.color((h && h[c]) || warn) }
    function normCell(t) { return t.toLowerCase().replace(/[\s,.;:!?，。、；：！？]/g, "") }
    // One folding level: each column's width (the widest across rows), the column start positions, the total width; which columns are change columns
    function measureLevel(d, level, nCols) {
        var folded = false, widths = [], diffs = []
        for (var r = 0; r < d.rows.length; ++r) {
            var f = d.rows[r].folds ? d.rows[r].folds[level] : d.rows[r].fold
            if (cellsText(f) !== cellsText(d.rows[r].full)) folded = true
        }
        for (var c = 0; c < nCols; ++c) {
            var isDiff = false
            for (var q = 0; q < d.rows.length; ++q) if (d.rows[q].full[c] && d.rows[q].full[c][0] === "d") isDiff = true
            var maxW = 0
            for (var rr = 0; rr < d.rows.length; ++rr) {
                var cells = d.rows[rr].folds ? d.rows[rr].folds[level] : d.rows[rr].fold
                var cell = cells[c]
                if (!cell) continue
                var txt = cell[1].length ? cell[1] : (isDiff ? " " : "")
                slotTm.font.weight = isDiff ? Font.DemiBold : Font.Normal
                slotTm.text = txt
                var w = Math.ceil(slotTm.advanceWidth) + (isDiff ? 18 : 0)
                if (isDiff && w < 24) w = 24
                if (w > maxW) maxW = w
            }
            widths.push(maxW); diffs.push(isDiff)
        }
        var offsets = [], cur = 0
        for (var j = 0; j < widths.length; ++j) { offsets.push(cur); cur += widths[j] + (j + 1 < widths.length ? 4 : 0) }
        return { w: widths, off: offsets, total: cur, diff: diffs, folded: folded }
    }
    // Whether each changed cell is the majority, tied or an outlier among the lanes: with two lanes both are outliers; with three or more, the most common reading is the majority, one tied with it is tied, and the rest are outliers
    function computeKinds(d, nCols) {
        var kinds = []
        for (var r = 0; r < d.rows.length; ++r) kinds.push([])
        for (var c = 0; c < nCols; ++c) {
            var counts = {}, maxN = 0, vals = []
            for (var q = 0; q < d.rows.length; ++q) {
                var cell = d.rows[q].full[c]
                var v = cell ? normCell(cell[1]) : ""
                vals.push(v)
                counts[v] = (counts[v] || 0) + 1
                if (counts[v] > maxN) maxN = counts[v]
            }
            var nMax = 0
            for (var key in counts) if (counts[key] === maxN) ++nMax
            for (var r2 = 0; r2 < d.rows.length; ++r2) {
                var n = counts[vals[r2]]
                kinds[r2].push(maxN === 1 || n < maxN ? 2 : (nMax > 1 ? 1 : 0))
            }
        }
        return kinds
    }
    function computeHues(d, nCols) {
        var hues = []
        for (var r = 0; r < d.rows.length; ++r) hues.push([])
        for (var c = 0; c < nCols; ++c) {
            var vals = [], order = [], weight = {}
            for (var q = 0; q < d.rows.length; ++q) {
                var cell = d.rows[q].full[c]
                var v = "=" + (cell ? normCell(cell[1]) : "")
                vals.push(v)
                if (weight[v] === undefined) { weight[v] = 0; order.push(v) }
                weight[v] += d.rows[q].ids.length
            }
            // Stable sort: equal weights keep the order of the rows
            var ranked = order.slice().sort(function (a, b) { return weight[b] - weight[a] })
            for (var r2 = 0; r2 < d.rows.length; ++r2) hues[r2].push(readingHues[ranked.indexOf(vals[r2]) % readingHues.length])
        }
        return hues
    }
    function recomputeSlots() {
        var d = choiceData
        var longest = 0
        if (d !== null) for (var r = 0; r < d.rows.length; ++r) longest = Math.max(longest, cellsText(d.rows[r].full).length)
        isLong = longest > 48
        if (d === null || !d.aligned || d.rows.length === 0) { slotLevels = []; cellKinds = []; cellHues = []; return }
        var nCols = d.rows[0].full.length
        var nLevels = d.rows[0].folds ? d.rows[0].folds.length : 1
        var levels = []
        for (var l = 0; l < nLevels; ++l) levels.push(measureLevel(d, l, nCols))
        slotLevels = levels
        cellKinds = computeKinds(d, nCols)
        cellHues = computeHues(d, nCols)
    }
    onChoiceDataChanged: { recomputeSlots(); noteEngaged() }
    onSizeIdxChanged: recomputeSlots()
    onLaneListChanged: if (laneOn) kickMulti()
    function kickMulti() { mEnergyAnim.stop(); mEnergy = 1; mEnergyAnim.restart() }

    function syncChoiceClock() {
        if (choiceOn && choiceData.cdTotal > 0) { cdLeft = choiceData.cd; cdAt = Date.now() }
        else cdLeft = 0
    }
    Timer {
        id: cdTick
        interval: 50; repeat: true
        running: root.counting
        onTriggered: root.cdLeft = Math.max(0, root.choiceData.cd - (Date.now() - root.cdAt))
    }
    SpringAnimation { id: mEnter; target: root; property: "mAppear"; to: 1; spring: 3.4; damping: 0.26; epsilon: 0.002; modulus: 0 }
    NumberAnimation { id: mExit; target: root; property: "mAppear"; to: 0; duration: root.dur(220); easing.type: Easing.InCubic; onStopped: if (root.mAppear <= 0.001) root.closeMulti() }
    NumberAnimation { id: mEnergyAnim; target: root; property: "mEnergy"; to: 0; duration: root.dur(900); easing.type: Easing.OutCubic }
    // When the choice card appears, the text stays in place first, and the changes light up only after 140 ms
    SequentialAnimation {
        id: emphAnim
        PauseAnimation { duration: 140 }
        NumberAnimation { target: root; property: "emph"; from: 0; to: 1; duration: 380; easing.type: Easing.OutCubic }
    }
    onChoiceOnChanged: {
        if (!choiceOn) hadCountdown = false
        if (choiceOn) {
            resetFull()
            emphAnim.stop(); emph = calm ? 1 : 0
            if (!calm) emphAnim.restart()
        } else { emphAnim.stop(); emph = 1 }
    }
    // A Scene with channels or a choice card arrives: the panel enters (not replayed if already on screen), and the countdown is updated from this Scene.
    function applyMulti() {
        mExit.stop()
        if (!multiShown) { multiShown = true; mAppear = 0 }
        if (calm) mAppear = 1
        else if (mAppear < 0.999 && !mEnter.running) mEnter.restart()
        syncChoiceClock()
    }
    // No channels and no choice card any more: cancelled, nothing heard, or already chosen. Cancel and completion hide at once (after completion the voice capsule goes on showing the result).
    function leaveMulti() {
        if (!multiShown) return
        if (!ui.exitImmediate && ui.voicePhase === 3 && voiceShown && !calm) {
            var w = multi.width, h = multi.height
            morphing = true; heldW = width; heldH = height; holdRelease.restart()
            closeMulti()
            capsule.takeOver(w, h, heard)
            return
        }
        if (ui.exitImmediate || ui.voicePhase === 3) { closeMulti(); return }
        if (mExit.running) return
        mEnter.stop(); mExit.restart()
    }
    function closeMulti() { mEnter.stop(); mExit.stop(); multiShown = false; mAppear = 0; resetFull(); cdLeft = 0; sawLive = false }
    property bool sawLive: false                // The forks were already on screen during recognition, so the choice card does not bring them in again
    onLiveDataChanged: if (liveData !== null && !listView) sawLive = true

    // A light running along the channel border: only on the edge, not into the surface; the characters in the middle keep a quiet background (Taijie's EdgeLight)
    // Silence countdown: the ring runs down clockwise, and beats once a second near the end. Both the capsule and the several-engines card draw it.
    component IdleRing: Canvas {
        id: idleRing
        width: 28; height: 28
        visible: root.idleCounting && !root.finished
        // With reduced motion the ring moves in whole seconds.
        readonly property real part: visible ? Math.min(1, (root.calm ? root.idleSecs * 1000 : root.idleLeft) / ui.voiceIdleTotal) * (root.calm ? 1 : root.idleIn) : 0
        readonly property color stroke: root.ending ? root.warn : root.paper
        onPartChanged: requestPaint()
        onStrokeChanged: requestPaint()
        onVisibleChanged: if (visible) requestPaint()
        onPaint: {
            var c = getContext("2d"); c.reset(); c.clearRect(0, 0, 28, 28)
            c.lineWidth = 2; c.lineCap = "round"
            c.strokeStyle = Qt.rgba(root.paper.r, root.paper.g, root.paper.b, 0.18)
            c.beginPath(); c.arc(14, 14, 12.5, 0, 2 * Math.PI); c.stroke()
            if (part <= 0) return
            c.strokeStyle = stroke
            c.beginPath(); c.arc(14, 14, 12.5, -Math.PI / 2, -Math.PI / 2 + 2 * Math.PI * part); c.stroke()
        }
        NumberAnimation { id: idleBeat; target: idleRing; property: "scale"; from: 1.22; to: 1; duration: root.dur(420); easing.type: Easing.OutCubic }
        Connections { target: root; function onIdleSecsChanged() { if (root.ending && !root.calm) idleBeat.restart() } }
    }

    component EdgeLight: Canvas {
        id: el
        property color hue: "white"
        property real pos: 2
        property real halfW: 0.28
        property real peak: 0
        property real radius: 12
        property real lineW: 2
        visible: peak > 0.004 && pos > -halfW && pos < 1 + halfW
        onPosChanged: requestPaint()
        onPeakChanged: requestPaint()
        onHalfWChanged: requestPaint()
        onHueChanged: requestPaint()
        onWidthChanged: requestPaint()
        onHeightChanged: requestPaint()
        function c01(v) { return Math.max(0, Math.min(1, v)) }
        function at(x) { return Qt.rgba(hue.r, hue.g, hue.b, peak * Math.max(0, 1 - Math.abs(x - pos) / halfW)) }
        onPaint: {
            var c = getContext("2d")
            c.reset()
            c.clearRect(0, 0, width, height)
            if (width <= 2 || height <= 2 || !visible) return
            var g = c.createLinearGradient(0, 0, width, 0)
            var xs = [0, c01(pos - halfW), c01(pos), c01(pos + halfW), 1]
            for (var i = 0; i < xs.length; ++i) g.addColorStop(xs[i], at(xs[i]))
            c.strokeStyle = g
            c.lineWidth = lineW
            var o = lineW / 2
            c.beginPath()
            c.roundedRect(o, o, width - lineW, height - lineW, radius - o, radius - o)
            c.stroke()
        }
    }

    // Selection rate strip: between the title row and the channels, one cell per engine, showing the share of its text you picked over the last 90 days (the number and a 0 to 100% bar) and the count.
    // An engine without records reads "无记录" (no records), not 0%. On the choice card, the engine of the highlighted row reads brightest with the selected green, and the others step back,
    // and engines without text on the card are dimmed: moving the highlight shows whose record it is.
    // While recognition goes on, the cell of every engine that has not finished blinks its frame; it stops when that engine is done,
    // so at the last moment you see which ones are still being waited for (steady with reduced motion).
    component RecordStrip: Item {
        id: strip
        property var lit: null            // Choice card: the list of engine ids for the highlighted row; null in the channel view
        property bool fillAnim: true      // The bar grows from 0 into place (only in the channel view)
        readonly property var cells: root.recordList
        readonly property int n: cells.length
        readonly property real capW: 52
        readonly property real cellGap: 8
        readonly property real cellsX: capW + 10
        readonly property real cellW: n > 0 ? Math.floor((width - cellsX - (n - 1) * cellGap) / n) : 0
        height: root.recordH
        visible: n > 0 && !root.compact
        objectName: "recordStrip"
        Accessible.role: Accessible.StaticText
        Accessible.name: "近 90 天被你选中的比例"

        Column {
            x: 2
            width: strip.capW
            anchors.verticalCenter: parent.verticalCenter
            spacing: 1
            Text { text: "选中率"; color: root.paper; font.family: root.pal.family; font.pixelSize: root.laneBadgePx; font.weight: Font.Medium }
            Text { text: "近 90 天"; color: root.vmute; font.family: root.pal.family; font.pixelSize: Math.max(10, root.laneBadgePx - 2) }
        }
        Repeater {
            model: strip.cells
            delegate: Rectangle {
                id: cell
                objectName: "recordCell"
                required property int index
                required property var modelData
                readonly property color hue: Qt.color(modelData.color)
                readonly property bool has: modelData.pct !== undefined
                readonly property bool onCard: {
                    if (strip.lit === null || !root.choiceOn) return true
                    for (var i = 0; i < root.choiceData.rows.length; ++i)
                        if (root.choiceData.rows[i].ids.indexOf(modelData.id) >= 0) return true
                    return false
                }
                readonly property bool isLit: strip.lit === null || strip.lit.indexOf(modelData.id) >= 0
                readonly property bool marked: strip.lit !== null && isLit && onCard
                readonly property bool working: root.laneOn && root.laneList.some(function (l) { return l.id === modelData.id && (l.state === "listen" || l.state === "recognizing") })
                readonly property real inner: width - 16
                x: strip.cellsX + index * (strip.cellW + strip.cellGap)
                width: strip.cellW
                height: strip.height
                radius: 10
                color: Qt.rgba(hue.r, hue.g, hue.b, marked ? 0.14 : 0.08)
                border.width: 1
                border.color: marked ? Qt.rgba(root.good.r, root.good.g, root.good.b, 0.6) : Qt.rgba(hue.r, hue.g, hue.b, 0.2)
                opacity: !onCard ? 0.5 : (isLit ? 1 : 0.8)
                Behavior on opacity { enabled: root.multiShown && !root.calm; NumberAnimation { duration: root.dur(160); easing.type: Easing.OutCubic } }
                Behavior on color { enabled: root.multiShown && !root.calm; ColorAnimation { duration: root.dur(160) } }
                Behavior on border.color { enabled: root.multiShown && !root.calm; ColorAnimation { duration: root.dur(160) } }
                property real shown: strip.fillAnim && !root.calm ? 0 : 1
                Component.onCompleted: shown = 1
                Behavior on shown { enabled: strip.fillAnim && !root.calm; NumberAnimation { duration: root.dur(420); easing.type: Easing.OutCubic } }

                Rectangle {   // Still working: the frame blinks. All cells follow one clock, so they blink together.
                    objectName: "recordWorking"
                    anchors.fill: parent
                    visible: cell.working
                    radius: cell.radius
                    color: Qt.rgba(cell.hue.r, cell.hue.g, cell.hue.b, 0.1)
                    border.width: 2
                    border.color: root.pal.dark ? Qt.lighter(cell.hue, 1.25) : cell.hue
                    opacity: root.calm ? 1 : 0.55 + 0.45 * Math.cos(root.t * 7)
                }

                Text {
                    id: cellName
                    x: 8
                    anchors.top: parent.top
                    anchors.topMargin: 5
                    text: modelData.name
                    color: cell.hue
                    font.family: root.pal.family; font.pixelSize: root.laneBadgePx; font.weight: Font.Medium
                }
                Text {   // Times picked: shown only when it fits beside the name
                    id: cellCount
                    objectName: "recordCount"
                    anchors.right: parent.right
                    anchors.rightMargin: 8
                    anchors.verticalCenter: cellName.verticalCenter
                    visible: cell.has && cellName.implicitWidth + 8 + implicitWidth <= cell.inner
                    text: cell.has ? modelData.won + "处" : ""
                    color: root.vmute
                    font.family: root.pal.family; font.pixelSize: Math.max(10, root.laneBadgePx - 2)
                }
                Text {
                    id: cellPct
                    objectName: "recordPct"
                    anchors.right: parent.right
                    anchors.rightMargin: 8
                    anchors.bottom: parent.bottom
                    anchors.bottomMargin: 5
                    text: cell.has ? modelData.pct + "%" : "无记录"
                    color: cell.has ? root.paper : root.vmute
                    font.family: root.pal.family; font.pixelSize: Math.max(10, root.laneBadgePx - 1)
                    font.weight: cell.has ? Font.Bold : Font.Normal
                }
                Rectangle {
                    x: 8
                    anchors.verticalCenter: cellPct.verticalCenter
                    width: Math.max(12, cell.inner - cellPct.implicitWidth - 8)
                    height: 3
                    radius: 1.5
                    color: root.wash(0.12)
                    Rectangle {
                        objectName: "recordFill"
                        visible: cell.has && modelData.pct > 0
                        width: Math.max(3, parent.width * Math.min(100, modelData.pct) / 100 * cell.shown)
                        height: parent.height
                        radius: parent.radius
                        color: Qt.rgba(cell.hue.r, cell.hue.g, cell.hue.b, 0.95)
                    }
                }
            }
        }
    }

    Shadow {
        anchors.fill: undefined
        x: multi.x; y: multi.y; width: multi.width; height: multi.height
        visible: root.multiShown
        radiusOf: multi.radius
        layers: 10; step: 2
        alphaEach: 0.035
        opacity: multi.opacity
        scale: multi.scale
        transformOrigin: multi.transformOrigin
    }
    Rectangle {
        id: multi
        visible: root.multiShown
        x: (root.width - width) / 2
        // Anchored to the same edge as the capsule, so a change of size grows away from it
        y: root.voicePlace === 3 ? root.height - (root.noticeShown ? 72 : 0) - root.vpad - height + (1 - Math.min(root.mAppear, 1)) * 18
         : root.voicePlace === 2 ? (root.height - (root.noticeShown ? 72 : 0) - height) / 2
                                 : root.vpad - (1 - Math.min(root.mAppear, 1)) * 18
        width: root.multiW
        height: root.multiBoxH
        clip: true
        Behavior on width { enabled: root.multiShown && !root.calm && root.mAppear > 0.99; NumberAnimation { duration: root.dur(300); easing.type: Easing.OutQuint } }
        Behavior on height { enabled: root.multiShown && !root.calm && root.mAppear > 0.99; NumberAnimation { duration: root.dur(300); easing.type: Easing.OutQuint } }
        radius: Math.min(height / 2, root.sizeIdx > 0 ? 28 : 26)
        color: root.ink
        border.color: Qt.alpha(root.pal.mute, 0.28)
        opacity: Math.min(1, root.mAppear * 1.8)
        scale: 0.7 + 0.3 * Math.min(root.mAppear, 1.04)
        transformOrigin: root.voicePlace === 2 ? Item.Center : (root.voicePlace === 3 ? Item.Bottom : Item.Top)
        Accessible.role: Accessible.StaticText
        Accessible.name: root.choiceOn ? "选择更合适的语音结果，" + root.diffLabel : "语音输入：" + root.laneStatusText

        // ---------- Title row: channel view ----------
        // Recording dot: two halo rings spread outward; while recognizing it fades and breathes
        Item {
            id: mOrb
            visible: !root.choiceOn
            x: 20; width: 20; height: 20
            y: (root.headH - height) / 2
            Repeater {
                model: 2
                Rectangle {
                    id: mRing
                    required property int index
                    anchors.centerIn: parent
                    width: 10; height: 10; radius: 5
                    color: "transparent"
                    border.width: 1.5
                    border.color: root.live
                    opacity: 0
                    SequentialAnimation {
                        running: root.laneOn && root.countState("listen") > 0 && root.multiShown && !root.calm
                        loops: Animation.Infinite
                        PauseAnimation { duration: mRing.index * 900 }
                        ParallelAnimation {
                            NumberAnimation { target: mRing; property: "scale"; from: 1; to: 2.5; duration: 1800; easing.type: Easing.OutCubic }
                            NumberAnimation { target: mRing; property: "opacity"; from: 0.6; to: 0; duration: 1800; easing.type: Easing.OutQuad }
                        }
                        onStopped: mRing.opacity = 0
                    }
                }
            }
            Rectangle {
                anchors.centerIn: parent
                width: 10; height: 10; radius: 5
                readonly property bool rec: root.countState("listen") > 0
                color: rec ? root.live : root.paper
                opacity: rec ? 1 : 0.55 + 0.25 * Math.sin(root.t * 3.2)
                scale: rec ? 1 + 0.12 * Math.max(root.mEnergy, ui.voiceLevel) : 1
                Behavior on color { ColorAnimation { duration: root.dur(200) } }
                Behavior on scale { NumberAnimation { duration: root.dur(220); easing.type: Easing.OutBack } }
            }
            IdleRing { objectName: "multiIdleRing"; anchors.centerIn: parent }
        }
        // Bars: while listening they jump with text updates and volume; while recognizing, a beam of light sweeps from left to right
        Item {
            id: mBars
            visible: !root.choiceOn
            x: 20 + 20 + 12
            width: root.barsW
            height: root.headH
            clip: true
            Repeater {
                model: root.barCount
                Rectangle {
                    id: mBar
                    required property int index
                    readonly property bool rec: root.countState("listen") > 0
                    readonly property real env: 1 - 0.38 * Math.abs(index - 3) / 3
                    readonly property real e: Math.max(0.3, root.mEnergy, ui.voiceLevel)
                    readonly property real listenH: 5 + 17 * env * e * (0.5 + 0.5 * Math.sin(root.t * (3.0 + index * 0.37) + index * 0.9))
                    readonly property real pos: (root.t * 5.5) % (root.barCount + 3) - 1.5
                    readonly property real sweepH: 5 + 15 * Math.exp(-Math.pow(index - pos, 2) / 1.1)
                    x: index * 7
                    width: 3; radius: 1.5
                    height: root.calm ? 5 + 9 * env : (rec ? listenH : sweepH)
                    anchors.verticalCenter: parent.verticalCenter
                    color: root.paper
                    opacity: rec ? 0.95 : 0.7
                }
            }
        }
        Text {
            visible: !root.choiceOn
            x: 20 + 20 + 12 + root.barsW + 14
            y: (root.headH - height) / 2
            text: root.ending ? root.idleSecs + " 秒后结束" : root.laneStatusText
            color: root.ending ? root.warn : root.vmute
            font.family: root.pal.family; font.pixelSize: 15; font.weight: Font.Medium; font.letterSpacing: 0.6
        }
        Text {   // Some channels are ready and others still working: progress
            visible: root.laneOn && root.readyLanes > 0 && root.readyLanes < root.laneList.length
            x: multi.width - 24 - width - (root.laneOn ? 72 : 0)   // clear of the view toggle
            y: (root.headH - height) / 2
            text: root.readyLanes + "/" + root.laneList.length + " 已就绪"
            color: root.vmute
            font.family: root.pal.family; font.pixelSize: 12
        }

        // ---------- Title row: choice card ----------
        Rectangle {   // The dot is where listening was, now waiting for an answer
            visible: root.choiceOn
            x: 20 + 5; y: (root.headH - height) / 2
            width: 10; height: 10; radius: 5
            color: root.paper
            opacity: 0.8
        }
        Text {
            id: hdrTitle
            visible: root.choiceOn
            x: 20 + 20 + 12
            y: (root.headH - height) / 2
            text: root.compact ? root.choiceData.votes + "/" + root.choiceData.total + " 路一致" : "选择更合适的结果"
            color: root.paper
            font.family: root.pal.family; font.pixelSize: 15; font.weight: Font.Medium; font.letterSpacing: 0.6
        }
        Text {
            objectName: "choiceAutoLabel"
            visible: (root.counting && root.cdLeft > 0) || root.countdownStopped
            x: hdrTitle.x + hdrTitle.width + 14
            y: (root.headH - height) / 2
            text: root.countdownText
            color: root.warn
            font.family: root.pal.family; font.pixelSize: 12; font.weight: Font.Medium
        }
        Rectangle {   // Time left: a thin bar below the title row, shrinking to the right
            objectName: "choiceAutoBar"
            x: root.cardPad
            y: root.headH - 3
            height: 2; radius: 1
            visible: root.counting && root.cdLeft > 0
            width: (root.counting && root.choiceData !== null) ? (multi.width - 2 * root.cardPad) * root.clamp(root.cdLeft / Math.max(1, root.choiceData.cdTotal), 0, 1) : 0
            color: root.warn
            opacity: 0.85
        }
        Row {
            visible: root.choiceOn || root.laneOn
            anchors.right: parent.right
            anchors.rightMargin: root.cardPad
            y: (root.headH - height) / 2
            spacing: 10
            Rectangle {   // Fork view or one row per text
                objectName: "choiceViewToggle"
                visible: root.forkable || root.laneOn
                width: viewLabel.implicitWidth + 16
                height: 24
                radius: 8
                color: root.wash(viewMa.containsMouse ? 0.09 : 0.05)
                border.width: 1
                border.color: root.wash(0.1)
                anchors.verticalCenter: parent.verticalCenter
                Accessible.role: Accessible.Button
                Accessible.name: viewLabel.text
                Text {
                    id: viewLabel
                    anchors.centerIn: parent
                    text: root.listView ? "看分叉" : "看逐行"
                    color: root.vmute
                    font.family: root.pal.family; font.pixelSize: 11; font.weight: Font.Medium
                }
                MouseArea {
                    id: viewMa
                    anchors.fill: parent
                    hoverEnabled: true
                    cursorShape: Qt.PointingHandCursor
                    onClicked: { root.listView = !root.listView; if (root.listView) ui.choiceCompose("", -1, -1, "") }
                }
            }
            Rectangle {   // Which text the rows show: a two-state switch; both states are written out, and the current one is lit
                objectName: "choiceFocusToggle"
                visible: root.hasFolded && !root.compact && !root.forkOn
                width: segFocus.implicitWidth + segFull.implicitWidth + 2 * 14 + 6
                height: 24
                radius: 8
                color: root.wash(focusToggleMa.containsMouse ? 0.09 : 0.05)
                border.width: 1
                border.color: root.wash(0.1)
                anchors.verticalCenter: parent.verticalCenter
                Behavior on color { ColorAnimation { duration: root.dur(120) } }
                Accessible.role: Accessible.Button
                Accessible.name: root.focusDiffs ? "当前为差异聚焦，点击展开完整全文" : "当前为完整全文，点击切换差异聚焦"
                Rectangle {   // The lit half
                    x: 3 + (root.focusDiffs ? 0 : segFocus.implicitWidth + 14)
                    y: 3
                    width: (root.focusDiffs ? segFocus.implicitWidth : segFull.implicitWidth) + 14
                    height: parent.height - 6
                    radius: 6
                    color: root.focusDiffs ? Qt.rgba(root.warn.r, root.warn.g, root.warn.b, 0.2) : root.wash(0.16)
                    Behavior on x { enabled: root.multiShown && !root.calm; NumberAnimation { duration: root.dur(150); easing.type: Easing.OutCubic } }
                    Behavior on width { enabled: root.multiShown && !root.calm; NumberAnimation { duration: root.dur(150); easing.type: Easing.OutCubic } }
                    Behavior on color { ColorAnimation { duration: root.dur(150) } }
                }
                Text {
                    id: segFocus
                    x: 3 + 7
                    anchors.verticalCenter: parent.verticalCenter
                    text: "差异聚焦"
                    color: root.focusDiffs ? root.warn : root.vmute
                    font.family: root.pal.family; font.pixelSize: 11; font.weight: Font.Medium
                }
                Text {
                    id: segFull
                    x: 3 + segFocus.implicitWidth + 14 + 7
                    anchors.verticalCenter: parent.verticalCenter
                    text: "完整全文"
                    color: root.focusDiffs ? root.vmute : root.paper
                    font.family: root.pal.family; font.pixelSize: 11; font.weight: Font.Medium
                }
                MouseArea {
                    id: focusToggleMa
                    anchors.fill: parent
                    hoverEnabled: true
                    cursorShape: Qt.PointingHandCursor
                    onClicked: { root.focusDiffs = !root.focusDiffs; root.rowOverrides = ({}) }
                }
            }
            Text {
                anchors.verticalCenter: parent.verticalCenter
                text: root.diffLabel
                color: root.choiceOn && root.choiceData.aligned && root.choiceData.differences > 0 ? root.warn : root.vmute
                font.family: root.pal.family; font.pixelSize: 12; font.weight: Font.Medium
            }
        }

        // ---------- Selection rate strip (one each in the channel view and the choice card, same position) ----------
        RecordStrip {
            id: mRecord
            x: root.cardPad
            y: root.headH
            width: multi.width - 2 * root.cardPad
            lit: root.choiceOn ? root.litIds : null
            fillAnim: !root.choiceOn
        }

        // ---------- Views hand over by fading in: the start screen, the live forks, the lanes, the fork view and the rows ----------
        component Arrive: NumberAnimation { property: "opacity"; from: 0; to: 1; duration: root.dur(260); easing.type: Easing.OutCubic }

        // ---------- Still recognizing: the lanes spliced into one sentence with its forks ----------
        Item {
            visible: root.liveForkOn
            onVisibleChanged: if (visible && !root.calm) liveArrive.restart()
            Arrive on opacity { id: liveArrive; running: false }
            x: root.cardPad
            y: root.headH + root.recordBlockH
            width: root.baseCardW - 2 * root.cardPad
            height: root.liveBodyH
            clip: true
            ForkView {
                id: liveView
                objectName: "liveForkView"
                motion: root.k
                width: parent.width
                frameStyle: ui.forkFrame
                frameColor: ui.forkFrameColor
                height: implicitHeight
                y: parent.height - implicitHeight          // too tall for the screen: the newest end stays in view
                choice: root.liveData
                interactive: false
                reserve: true
                idleText: root.liveIdleText
                clock: root.t
                level: ui.voiceLevel
                minReadings: root.laneList.length >= 3 ? 3 : 2
                family: root.pal.family
                textPx: root.laneTxtPx
                ink: root.ink; paper: root.paper; mute: root.vmute; good: root.good; warn: root.warn
            }
            Column {   // Start screen: nothing heard yet
                objectName: "liveStart"
                visible: root.liveData === null
                anchors.centerIn: parent
                width: parent.width
                spacing: 14
                Text {
                    width: parent.width
                    horizontalAlignment: Text.AlignHCenter
                    text: "请说话，分歧点会排在这里"
                    color: root.vmute
                    font.family: root.pal.family; font.pixelSize: root.laneTxtPx
                }
                Row {
                    anchors.horizontalCenter: parent.horizontalCenter
                    scale: Math.min(1, parent.width / Math.max(1, width))   // many engines still fit on the one line
                    spacing: 14
                    Repeater {
                        model: root.laneOn ? root.laneList : []
                        delegate: Row {
                            required property var modelData
                            readonly property bool out: modelData.state === "failed" || modelData.state === "no_speech"
                            spacing: 5
                            opacity: out ? 0.45 : 1
                            Rectangle { width: 7; height: 7; radius: 3.5; color: modelData.color; anchors.verticalCenter: parent.verticalCenter }
                            Text { text: modelData.name; color: root.vmute; font.family: root.pal.family; font.pixelSize: root.laneBadgePx }
                        }
                    }
                }
            }
        }

        // ---------- Channel view: one horizontal row per engine ----------
        Column {
            id: liveCol
            visible: root.laneOn && !root.liveForkOn
            onVisibleChanged: if (visible && !root.calm) lanesArrive.restart()
            Arrive on opacity { id: lanesArrive; running: false }
            x: root.cardPad
            y: root.headH + root.recordBlockH
            width: multi.width - 2 * root.cardPad
            spacing: root.laneGap
            Repeater {
                id: liveRep
                objectName: "dualLaneRep"
                model: root.laneOn ? root.laneList : []
                delegate: Rectangle {
                    id: lane
                    required property int index
                    required property var modelData
                    readonly property string st: modelData.state
                    readonly property var marks: root.laneMarks(modelData.marks)
                    readonly property var hues: root.laneHues(modelData.groups)
                    readonly property color laneColor: Qt.color(modelData.color)
                    readonly property bool ready: st === "ready"
                    readonly property bool dormant: st === "failed" || st === "no_speech"
                    readonly property string plain: root.cellsText(marks)
                    readonly property real textW: width - 2 * 12 - root.laneLeftW - 12
                    // The rich text is a few pixels taller than lines times line height: compute by line count, so it is not always taller than the viewport and a useless fade appears at the top
                    readonly property real textH: Math.max(1, Math.min(root.laneMaxLines, Math.round(ltxt.contentHeight / root.laneLineH))) * root.laneLineH
                    readonly property real tintAlpha: ready ? 0.17 : (dormant ? 0.045 : 0.13)
                    readonly property color surfaceTone: root.surfaceTint(laneColor, tintAlpha)
                    // The color lives only on the border: while the engine listens, a light runs along the edge (faster when recognizing), each new character makes it swell, and when ready it runs once and rests.
                    property real en: 0               // This channel's text: kicked to 1 whenever it changes, then decays
                    property real phase: index * 0.6
                    property real settle: 1
                    readonly property real sweep: ready ? (settle < 1 ? -0.45 + 1.9 * settle : 3) : (phase % 1.9) - 0.45
                    onPlainChanged: { enAnim.stop(); en = 1; enAnim.restart() }
                    NumberAnimation { id: enAnim; target: lane; property: "en"; to: 0; duration: root.dur(900); easing.type: Easing.OutCubic }
                    FrameAnimation {
                        running: root.multiShown && !root.calm && !lane.ready && !lane.dormant
                        onTriggered: lane.phase += frameTime * (lane.st === "recognizing" ? 0.95 : 0.42)
                    }
                    onReadyChanged: if (ready && !root.calm) settleAnim.restart()
                    NumberAnimation { id: settleAnim; target: lane; property: "settle"; from: 0; to: 1; duration: root.dur(820); easing.type: Easing.OutCubic }
                    width: liveCol.width
                    height: Math.max(root.laneLeftH, textH) + 24
                    radius: 12
                    color: surfaceTone
                    border.width: 1
                    border.color: ready ? Qt.rgba(root.good.r, root.good.g, root.good.b, 0.55)
                                        : (dormant ? root.wash(0.08) : Qt.rgba(laneColor.r, laneColor.g, laneColor.b, Math.min(0.5, 0.26 + 0.2 * en)))
                    Behavior on color { ColorAnimation { duration: root.dur(220) } }
                    Behavior on border.color { ColorAnimation { duration: root.dur(120) } }
                    Behavior on height { enabled: root.multiShown && !root.calm; NumberAnimation { duration: root.dur(200); easing.type: Easing.OutCubic } }
                    EdgeLight {
                        anchors.fill: parent
                        radius: parent.radius
                        hue: root.pal.dark ? Qt.lighter(lane.laneColor, 1.25) : lane.laneColor
                        pos: lane.sweep
                        halfW: 0.24 + 0.16 * lane.en
                        peak: root.calm || lane.dormant ? 0 : (lane.st === "listen" ? 0.7 + 0.3 * lane.en : (lane.st === "recognizing" ? 0.9 : (lane.settle < 1 ? 0.9 : 0)))
                    }
                    readonly property bool pickable: !dormant && plain.length > 0
                    Accessible.role: pickable ? Accessible.Button : Accessible.StaticText
                    Accessible.name: modelData.name + root.laneBadge(st) + (plain.length ? "：" + plain : "")
                    Accessible.onPressAction: if (pickable) ui.lanePick(index)

                    // The whole row is clickable: a click selects this lane's current text (while recognition is still going; the frontend turns it into SpeechChoose PICK_LANE). A channel with no text cannot be clicked.
                    Rectangle {
                        anchors.fill: parent
                        radius: parent.radius
                        color: root.wash(0.07)
                        visible: lane.pickable && laneMa.containsMouse
                    }
                    MouseArea {
                        id: laneMa
                        z: 10
                        anchors.fill: parent
                        enabled: lane.pickable
                        hoverEnabled: true
                        cursorShape: Qt.PointingHandCursor
                        onClicked: ui.lanePick(lane.index)
                    }

                    Column {
                        x: 12
                        width: root.laneLeftW
                        anchors.verticalCenter: parent.verticalCenter
                        spacing: 6
                        Row {
                            spacing: 6
                            Rectangle {
                                width: 8; height: 8; radius: 4
                                anchors.verticalCenter: parent.verticalCenter
                                color: lane.laneColor
                                opacity: lane.dormant ? 0.45 : 1.0
                            }
                            Text {
                                text: lane.modelData.name
                                color: lane.dormant ? root.vmute : lane.laneColor
                                font.family: root.pal.family; font.pixelSize: root.laneNamePx; font.weight: Font.Medium
                            }
                        }
                        Row {
                            spacing: 6
                            Item {
                                width: 20; height: 14
                                Repeater {
                                    model: 5
                                    Rectangle {
                                        required property int index
                                        readonly property real env: 1 - 0.3 * Math.abs(index - 2) / 2
                                        visible: lane.st === "listen"
                                        x: index * 4; width: 2; radius: 1
                                        height: root.calm ? 4 + 5 * env : 3 + 10 * env * Math.max(0.25, lane.en) * (0.5 + 0.5 * Math.sin(root.t * (3 + index * 0.4) + index))
                                        anchors.verticalCenter: parent.verticalCenter
                                        color: lane.laneColor
                                    }
                                }
                                Repeater {
                                    model: 3
                                    Rectangle {
                                        required property int index
                                        visible: lane.st === "recognizing"
                                        x: index * 7; width: 4; height: 4; radius: 2
                                        anchors.verticalCenter: parent.verticalCenter
                                        color: root.paper
                                        opacity: root.calm ? 0.7 : 0.25 + 0.75 * Math.max(0, Math.sin(root.t * 4.5 - index * 0.9))
                                    }
                                }
                                Canvas {   // Ready: a check mark drawn as a stroke
                                    visible: lane.st === "ready"
                                    width: 14; height: 14
                                    anchors.verticalCenter: parent.verticalCenter
                                    property real progress: lane.ready ? 1 : 0
                                    Behavior on progress { NumberAnimation { duration: root.dur(280); easing.type: Easing.OutCubic } }
                                    onProgressChanged: requestPaint()
                                    onPaint: {
                                        var c = getContext("2d"); c.reset(); c.clearRect(0, 0, 14, 14)
                                        if (progress <= 0) return
                                        c.strokeStyle = root.good; c.lineWidth = 2; c.lineCap = "round"; c.lineJoin = "round"
                                        var p = [[2, 7.5], [5.5, 11], [12, 3.5]]
                                        var len1 = 4.95, len2 = 9.2, d = (len1 + len2) * progress
                                        c.beginPath(); c.moveTo(p[0][0], p[0][1])
                                        if (d <= len1) { var f = d / len1; c.lineTo(p[0][0] + (p[1][0] - p[0][0]) * f, p[0][1] + (p[1][1] - p[0][1]) * f) }
                                        else { c.lineTo(p[1][0], p[1][1]); var g = (d - len1) / len2; c.lineTo(p[1][0] + (p[2][0] - p[1][0]) * g, p[1][1] + (p[2][1] - p[1][1]) * g) }
                                        c.stroke()
                                    }
                                }
                                Rectangle {
                                    visible: lane.dormant
                                    width: 10; height: 2; radius: 1
                                    anchors.verticalCenter: parent.verticalCenter
                                    color: root.vmute
                                }
                            }
                            Text {
                                anchors.verticalCenter: parent.verticalCenter
                                text: root.laneBadge(lane.st)
                                color: lane.st === "listen" ? lane.laneColor : root.laneBadgeColor(lane.st)
                                font.family: root.pal.family; font.pixelSize: root.laneBadgePx; font.weight: Font.Medium
                            }
                        }
                    }

                    // Channel text: the newest lines stay in view; when older lines scroll out, a soft fade appears at the top
                    Item {
                        id: lvp
                        x: 12 + root.laneLeftW + 12
                        width: lane.textW
                        height: parent.height - 24
                        y: 12
                        clip: true
                        Text {
                            id: ltxt
                            width: parent.width
                            y: height <= lvp.height + 6 ? (lvp.height - height) / 2 : lvp.height - height
                            text: lane.plain.length ? root.marksToHtml(lane.marks, 0.8, 0, false, undefined, false, lane.hues) : '<span style="color:' + root.vmute + '">' + root.esc(root.laneHint(lane.st)) + '</span>'
                            textFormat: Text.RichText
                            wrapMode: Text.Wrap
                            color: root.paper
                            font.family: root.pal.family; font.pixelSize: root.laneTxtPx
                            lineHeightMode: Text.FixedHeight
                            lineHeight: root.laneLineH
                            Behavior on y { enabled: !root.calm; NumberAnimation { duration: root.dur(160); easing.type: Easing.OutCubic } }
                        }
                        Rectangle {
                            width: parent.width
                            height: Math.min(lvp.height * 0.45, root.laneLineH * 0.85)
                            visible: ltxt.height > lvp.height + 6
                            gradient: Gradient {
                                GradientStop { position: 0; color: lane.surfaceTone }
                                GradientStop { position: 1; color: Qt.rgba(lane.surfaceTone.r, lane.surfaceTone.g, lane.surfaceTone.b, 0) }
                            }
                        }
                    }
                }
            }
        }

        // ---------- Choice card: the sentence with its forks ----------
        ForkView {
            id: forkView
            objectName: "forkView"
            visible: root.forkOn
            onVisibleChanged: {
                if (!visible) return
                if (root.sawLive) arriveFrom(liveView.camX)
                else { camX = 0; if (!root.calm) forksArrive.restart() }
            }
            Arrive on opacity { id: forksArrive; running: false }
            motion: root.k
            entrance: !root.sawLive
            frameStyle: ui.forkFrame
            frameColor: ui.forkFrameColor
            homophones: ui.forkHomophone
            prechain: ui.forkPrechain
            x: root.cardPad
            y: root.headH + root.recordBlockH
            width: root.baseCardW - 2 * root.cardPad
            choice: root.choiceOn ? root.choiceData : null
            family: root.pal.family
            textPx: root.laneTxtPx
            ink: root.ink; paper: root.paper; mute: root.vmute; good: root.good; warn: root.warn
            onTicked: ui.forkTick()
            onComposed: (text) => ui.choiceCompose(text, forkView.flag("suffix"), forkView.flag("translate"), text === "" ? "" : forkView.marksOf(forkView.picks))
            onCommitted: (text) => ui.choicePickText(root.clampHl(root.choiceData.highlight), text, forkView.flag("suffix"), forkView.flag("translate"), forkView.marksOf(forkView.picks))
        }

        // ---------- Choice card: one row per text ----------
        Column {
            id: choiceCol
            visible: root.choiceOn && !root.forkOn
            onVisibleChanged: if (visible && !root.calm) rowsArrive.restart()
            Arrive on opacity { id: rowsArrive; running: false }
            x: root.cardPad
            y: root.headH + root.recordBlockH
            width: multi.width - 2 * root.cardPad
            spacing: root.laneGap
            Repeater {
                id: choiceRep
                objectName: "choiceLaneRep"
                model: root.choiceOn ? root.choiceData.rows : []
                onItemAdded: sel.retarget()
                onItemRemoved: sel.retarget()
                delegate: Rectangle {
                    id: crow
                    required property int index
                    required property var modelData
                    readonly property bool selected: root.choiceOn && root.clampHl(root.choiceData.highlight) === index
                    readonly property bool showFull: root.compact || root.isRowFull(index)
                    readonly property bool useAligned: root.alignedFits && !showFull
                    readonly property var plainCells: modelData.full
                    readonly property string plain: root.cellsText(modelData.full)
                    readonly property bool hasFoldedText: root.cellsText(root.foldOf(modelData)) !== plain
                    readonly property var whos: modelData.ids
                    readonly property bool isMerged: whos.length > 1
                    readonly property color firstColor: Qt.color(modelData.colors[0] || "#9aa0a8")
                    readonly property color lastColor: Qt.color(modelData.colors[modelData.colors.length - 1] || "#9aa0a8")
                    property real lift: selected ? 1 : 0       // The row about to be picked reads brightest
                    Behavior on lift { enabled: root.multiShown && !root.calm; NumberAnimation { duration: root.dur(160); easing.type: Easing.OutCubic } }
                    readonly property string diffBadge: (root.compact || root.choiceData === null || root.choiceData.rows.length < 3) ? "" : (!root.choiceData.aligned ? "差异较大" : (modelData.diffs > 0 ? modelData.diffs + " 处不同" : ""))
                    readonly property real tintAlpha: ma.containsMouse ? 0.18 : (selected ? 0.17 : 0.13)
                    readonly property color surfaceTone: root.surfaceTint(firstColor, tintAlpha)
                    readonly property color rightSurfaceTone: root.surfaceTint(lastColor, tintAlpha)
                    readonly property real textW: width - 2 * 12 - root.laneLeftW - 12 - (root.hasFolded ? 48 : 0)
                    readonly property real maxTextH: Math.max(root.laneLineH * 2, root.perRowMaxH - 24)
                    readonly property real vpH: useAligned ? (root.laneLineH + 10) : Math.min(Math.max(ctxt.contentHeight, root.laneLineH), maxTextH)
                    readonly property real rowH: Math.max(root.laneLeftH, leftCol.implicitHeight, vpH) + 24
                    readonly property bool overflowing: !useAligned && ctxt.contentHeight > cflick.height + 1
                    width: choiceCol.width
                    height: rowH
                    visible: !(root.compact && index > 0)
                    radius: 12
                    gradient: Gradient {
                        orientation: Gradient.Horizontal
                        GradientStop { position: root.columnPos(crow.whos.length, 0); color: root.columnColor(crow.modelData.colors, 0, crow.tintAlpha) }
                        GradientStop { position: root.columnPos(crow.whos.length, 1); color: root.columnColor(crow.modelData.colors, 1, crow.tintAlpha) }
                        GradientStop { position: root.columnPos(crow.whos.length, 2); color: root.columnColor(crow.modelData.colors, 2, crow.tintAlpha) }
                        GradientStop { position: root.columnPos(crow.whos.length, 3); color: root.columnColor(crow.modelData.colors, 3, crow.tintAlpha) }
                        GradientStop { position: root.columnPos(crow.whos.length, 4); color: root.columnColor(crow.modelData.colors, 4, crow.tintAlpha) }
                        GradientStop { position: root.columnPos(crow.whos.length, 5); color: root.columnColor(crow.modelData.colors, 5, crow.tintAlpha) }
                        GradientStop { position: root.columnPos(crow.whos.length, 6); color: root.columnColor(crow.modelData.colors, 6, crow.tintAlpha) }
                        GradientStop { position: root.columnPos(crow.whos.length, 7); color: root.columnColor(crow.modelData.colors, 7, crow.tintAlpha) }
                        GradientStop { position: root.columnPos(crow.whos.length, 8); color: root.columnColor(crow.modelData.colors, 8, crow.tintAlpha) }
                        GradientStop { position: root.columnPos(crow.whos.length, 9); color: root.columnColor(crow.modelData.colors, 9, crow.tintAlpha) }
                    }
                    border.width: isMerged ? 0 : 1
                    border.color: Qt.rgba(firstColor.r, firstColor.g, firstColor.b, ma.containsMouse ? 0.62 : 0.36)
                    Behavior on height { enabled: root.multiShown && !root.calm; NumberAnimation { duration: root.dur(160); easing.type: Easing.OutCubic } }
                    Accessible.role: Accessible.Button
                    Accessible.name: modelData.name + (selected ? "，已选中" : "") + "：" + plain

                    // Merged item: a gradient border from left to right
                    Canvas {
                        visible: crow.isMerged
                        anchors.fill: parent
                        property real borderAlpha: ma.containsMouse ? 0.62 : 0.38
                        onWidthChanged: requestPaint()
                        onHeightChanged: requestPaint()
                        onBorderAlphaChanged: requestPaint()
                        onVisibleChanged: requestPaint()
                        onPaint: {
                            var c = getContext("2d")
                            c.reset()
                            c.clearRect(0, 0, width, height)
                            if (width <= 2 || height <= 2) return
                            var g = c.createLinearGradient(0, 0, width, 0)
                            var cols = crow.modelData.colors
                            for (var i = 0; i < Math.min(cols.length, 5) * 2; ++i) {
                                var col = Qt.color(cols[Math.min(Math.floor(i / 2), cols.length - 1)])
                                g.addColorStop(root.columnPos(cols.length, i), Qt.rgba(col.r, col.g, col.b, borderAlpha))
                            }
                            c.strokeStyle = g
                            c.lineWidth = 1
                            var r = 11.5
                            var x = 0.5, y = 0.5, w = width - 1, h = height - 1
                            c.beginPath()
                            c.moveTo(x + r, y)
                            c.lineTo(x + w - r, y)
                            c.arcTo(x + w, y, x + w, y + r, r)
                            c.lineTo(x + w, y + h - r)
                            c.arcTo(x + w, y + h, x + w - r, y + h, r)
                            c.lineTo(x + r, y + h)
                            c.arcTo(x, y + h, x, y + h - r, r)
                            c.lineTo(x, y + r)
                            c.arcTo(x, y, x + r, y, r)
                            c.closePath()
                            c.stroke()
                        }
                    }

                    // A vertical rail after each change column: the same change is read down vertically across the engines
                    Repeater {
                        model: crow.useAligned ? root.slotInfo.w.length : 0
                        delegate: Rectangle {
                            required property int index
                            visible: root.slotInfo.diff[index] === true
                            x: 12 + root.laneLeftW + 12 + root.slotInfo.off[index]
                            y: crow.index > 0 ? -root.laneGap : 0
                            width: root.slotInfo.w[index]
                            height: crow.height + (crow.index > 0 ? root.laneGap : 0)
                            radius: 8
                            color: Qt.rgba(root.paper.r, root.paper.g, root.paper.b, 0.02 * root.emph)
                            border.width: 1
                            border.color: Qt.rgba(root.paper.r, root.paper.g, root.paper.b, 0.08 * root.emph)
                        }
                    }

                    // The left column: engine name (merged items joined by their own colors), number, count of differences or characters
                    Column {
                        id: leftCol
                        x: 12
                        width: root.laneLeftW
                        anchors.verticalCenter: parent.verticalCenter
                        spacing: 6
                        Text {
                            width: parent.width
                            text: (root.compact && crow.index === 0) ? crow.whos.length + " 路一致" : root.namesHtml(crow.modelData.names, crow.modelData.colors)
                            textFormat: Text.RichText
                            color: root.paper
                            font.family: root.pal.family; font.pixelSize: root.laneNamePx; font.weight: Font.Medium
                            wrapMode: Text.Wrap
                        }
                        Row {
                            spacing: 6
                            Rectangle {
                                width: 20; height: 16; radius: 5
                                color: crow.selected ? root.good : root.wash(0.12)
                                Behavior on color { ColorAnimation { duration: root.dur(140) } }
                                Text {
                                    anchors.centerIn: parent
                                    text: String(crow.index + 1)
                                    color: crow.selected ? root.ink : root.paper
                                    font.family: root.pal.family; font.pixelSize: 11; font.weight: Font.Bold
                                }
                            }
                            Text {
                                visible: crow.diffBadge.length > 0 || crow.plain.length >= 40
                                text: crow.diffBadge.length > 0 ? crow.diffBadge : crow.plain.length + "字"
                                color: crow.diffBadge.length > 0 ? root.warn : root.vmute
                                font.family: root.pal.family; font.pixelSize: Math.max(10, root.laneBadgePx - 1)
                                anchors.verticalCenter: parent.verticalCenter
                            }
                        }
                    }

                    // Aligned diff columns (when this row is not expanded to full text)
                    Item {
                        visible: crow.useAligned
                        x: 12 + root.laneLeftW + 12
                        y: 12
                        width: crow.textW
                        height: parent.height - 24
                        clip: true
                        Repeater {
                            model: crow.useAligned ? root.foldOf(crow.modelData) : []
                            delegate: Item {
                                required property int index
                                required property var modelData
                                readonly property bool isDiff: modelData[0] === "d"
                                readonly property bool isPureGap: isDiff && modelData[1].length === 0
                                readonly property bool isFoldMark: !isDiff && modelData[1] === "…"
                                readonly property int kind: root.kindAt(crow.index, index)
                                readonly property real kScale: kind === 2 ? 1 : (kind === 1 ? 0.85 : 0.75)
                                readonly property color hue: root.hueAt(crow.index, index)
                                x: index < root.slotInfo.off.length ? root.slotInfo.off[index] : 0
                                width: index < root.slotInfo.w.length ? root.slotInfo.w[index] : 0
                                height: parent.height
                                Rectangle {
                                    visible: isDiff
                                    anchors.verticalCenter: parent.verticalCenter
                                    width: parent.width
                                    height: root.laneLineH + 6
                                    radius: 6
                                    color: Qt.rgba(hue.r, hue.g, hue.b, (0.10 + 0.08 * crow.lift) * root.emph * kScale)
                                    border.width: 1
                                    border.color: Qt.rgba(hue.r, hue.g, hue.b, (0.32 + 0.30 * crow.lift) * root.emph * kScale)
                                }
                                Rectangle {
                                    visible: isPureGap
                                    anchors.centerIn: parent
                                    width: Math.min(14, Math.max(8, parent.width - 8))
                                    height: 2
                                    radius: 1
                                    color: root.tint(parent.hue, root.emph * (kind === 0 ? 0.85 : 1))
                                }
                                Text {
                                    visible: !isPureGap
                                    anchors.verticalCenter: parent.verticalCenter
                                    width: parent.width
                                    horizontalAlignment: (isDiff || isFoldMark) ? Text.AlignHCenter : Text.AlignLeft
                                    text: root.marksToHtml([modelData], root.emph, root.emph * (1 - 0.75 * crow.lift), true, [kind], false, [String(hue)])
                                    textFormat: Text.RichText
                                    color: root.paper
                                    font.family: root.pal.family
                                    font.pixelSize: isFoldMark ? Math.max(11, Math.round(root.laneTxtPx * 0.85)) : root.laneTxtPx
                                    lineHeightMode: Text.FixedHeight
                                    lineHeight: root.laneLineH
                                }
                            }
                        }
                    }

                    // Full text (this row is expanded, or the aligned columns do not fit): scrollable; when it does not fit, fades and a thin scrollbar appear at top and bottom
                    Item {
                        visible: !crow.useAligned
                        x: 12 + root.laneLeftW + 12
                        y: 12
                        width: crow.textW
                        height: parent.height - 24
                        Flickable {
                            id: cflick
                            anchors.fill: parent
                            contentWidth: width
                            contentHeight: ctxt.contentHeight
                            clip: true
                            interactive: false
                            boundsBehavior: Flickable.StopAtBounds
                            onContentHeightChanged: {
                                var maxY = Math.max(0, contentHeight - height)
                                if (contentY > maxY) contentY = maxY
                            }
                            Text {
                                id: ctxt
                                width: cflick.width - 6
                                y: height < cflick.height ? (cflick.height - height) / 2 : 0
                                text: root.marksToHtml(crow.plainCells, root.emph, root.emph * (1 - 0.75 * crow.lift), false, root.rowKinds(crow.index), true, root.rowHues(crow.index))
                                textFormat: Text.RichText
                                wrapMode: Text.Wrap
                                color: root.paper
                                font.family: root.pal.family; font.pixelSize: root.laneTxtPx
                                lineHeightMode: Text.FixedHeight
                                lineHeight: root.laneLineH
                                onTextChanged: cflick.contentY = 0
                            }
                        }
                        Rectangle {
                            anchors.top: parent.top
                            width: parent.width; height: Math.min(18, parent.height * 0.25)
                            visible: crow.overflowing && cflick.contentY > 2
                            gradient: Gradient {
                                GradientStop { position: 0; color: crow.isMerged ? Qt.rgba(root.ink.r, root.ink.g, root.ink.b, 0.88) : crow.surfaceTone }
                                GradientStop { position: 1; color: crow.isMerged ? Qt.rgba(root.ink.r, root.ink.g, root.ink.b, 0) : Qt.rgba(crow.surfaceTone.r, crow.surfaceTone.g, crow.surfaceTone.b, 0) }
                            }
                        }
                        Rectangle {
                            anchors.bottom: parent.bottom
                            width: parent.width; height: Math.min(20, parent.height * 0.25)
                            visible: crow.overflowing && (cflick.contentY + cflick.height < cflick.contentHeight - 2)
                            gradient: Gradient {
                                GradientStop { position: 0; color: crow.isMerged ? Qt.rgba(root.ink.r, root.ink.g, root.ink.b, 0) : Qt.rgba(crow.surfaceTone.r, crow.surfaceTone.g, crow.surfaceTone.b, 0) }
                                GradientStop { position: 1; color: crow.isMerged ? Qt.rgba(root.ink.r, root.ink.g, root.ink.b, 0.88) : crow.surfaceTone }
                            }
                        }
                        Rectangle {
                            visible: crow.overflowing
                            anchors.right: parent.right
                            width: 3; radius: 1.5
                            color: Qt.rgba(root.paper.r, root.paper.g, root.paper.b, 0.35)
                            y: cflick.height * (cflick.contentY / Math.max(1, cflick.contentHeight))
                            height: Math.max(14, cflick.height * (cflick.height / Math.max(1, cflick.contentHeight)))
                        }
                    }

                    // The whole row is clickable: a click confirms this item (the frontend turns it into a SpeechChoose confirm)
                    MouseArea {
                        id: ma
                        anchors.fill: parent
                        hoverEnabled: true
                        cursorShape: Qt.PointingHandCursor
                        onClicked: ui.choicePick(crow.index)
                        onWheel: function (wheel) {
                            if (!crow.overflowing) { wheel.accepted = false; return }
                            var maxY = Math.max(0, cflick.contentHeight - cflick.height)
                            cflick.contentY = Math.max(0, Math.min(maxY, cflick.contentY - wheel.angleDelta.y * 0.6))
                            wheel.accepted = true
                        }
                    }

                    // When this row has folded parts: a small pill "全文 / 聚焦" (full text / focus)
                    Rectangle {
                        visible: crow.hasFoldedText && !root.compact
                        anchors.right: parent.right
                        anchors.verticalCenter: parent.verticalCenter
                        anchors.rightMargin: 10
                        width: cellToggleLbl.implicitWidth + 12
                        height: 18
                        radius: 6
                        color: cellToggleMa.containsMouse ? root.wash(0.16) : root.wash(0.08)
                        Behavior on color { ColorAnimation { duration: root.dur(120) } }
                        Text {
                            id: cellToggleLbl
                            anchors.centerIn: parent
                            text: crow.showFull ? "聚焦" : "全文"
                            color: crow.showFull ? root.warn : root.vmute
                            font.family: root.pal.family; font.pixelSize: Math.max(10, root.laneBadgePx - 1); font.weight: Font.Medium
                        }
                        MouseArea {
                            id: cellToggleMa
                            anchors.fill: parent
                            hoverEnabled: true
                            cursorShape: Qt.PointingHandCursor
                            onClicked: root.toggleRowFull(crow.index)
                        }
                    }
                }
            }
        }

        // Reading bar: the folded diff columns are only fragments, so here the full sentence of the currently highlighted lane is written out, with changes still marked, so the fragments do not lose their context
        Rectangle {
            id: readStrip
            objectName: "readStrip"
            readonly property var row: root.readOn ? root.choiceData.rows[root.pickRow] : null
            readonly property color tone: row ? Qt.color(row.colors[0] || "#9aa0a8") : "#9aa0a8"
            visible: root.readOn
            x: root.cardPad
            y: root.headH + root.recordBlockH + root.choiceBodyH + root.laneGap
            width: multi.width - 2 * root.cardPad
            // However long the sentence, it takes at most readMaxLines lines: rich text does not honor maximumLineCount or elide, so the viewport clips it, and what does not fit fades out at the bottom.
            readonly property int readMaxLines: 4
            readonly property real readTextH: Math.max(1, Math.min(readMaxLines, Math.round(rtxt.contentHeight / root.laneLineH))) * root.laneLineH
            readonly property bool readOverflow: rtxt.contentHeight > readTextH + 6
            height: root.readOn ? Math.max(root.laneLeftH, readTextH) + 24 : 0
            radius: 12
            color: row ? root.surfaceTint(tone, 0.07) : "transparent"
            border.width: 1
            border.color: Qt.rgba(tone.r, tone.g, tone.b, 0.28)
            Behavior on height { enabled: root.multiShown && !root.calm; NumberAnimation { duration: root.dur(160); easing.type: Easing.OutCubic } }
            Accessible.role: Accessible.StaticText
            Accessible.name: row ? "整句，" + row.name + "：" + root.cellsText(row.full) : ""
            Column {
                x: 12
                width: root.laneLeftW
                anchors.verticalCenter: parent.verticalCenter
                spacing: 4
                Text {
                    width: parent.width
                    text: readStrip.row ? root.namesHtml(readStrip.row.names, readStrip.row.colors) : ""
                    textFormat: Text.RichText
                    color: root.paper
                    font.family: root.pal.family; font.pixelSize: root.laneNamePx; font.weight: Font.Medium
                    wrapMode: Text.Wrap
                }
                Text { text: "整句"; color: root.vmute; font.family: root.pal.family; font.pixelSize: Math.max(10, root.laneBadgePx - 1) }
            }
            Item {
                id: rview
                x: 12 + root.laneLeftW + 12
                y: 12
                width: parent.width - x - 12
                height: parent.height - 24
                clip: true
                Text {
                    id: rtxt
                    width: parent.width
                    y: contentHeight <= parent.height ? (parent.height - contentHeight) / 2 : 0
                    text: readStrip.row ? root.marksToHtml(readStrip.row.full, root.emph, root.emph * 0.3, false, root.rowKinds(root.pickRow), true, root.rowHues(root.pickRow)) : ""
                    textFormat: Text.RichText
                    wrapMode: Text.Wrap
                    color: root.paper
                    font.family: root.pal.family; font.pixelSize: root.laneTxtPx
                    lineHeightMode: Text.FixedHeight
                    lineHeight: root.laneLineH
                }
                Rectangle {
                    anchors.bottom: parent.bottom
                    width: parent.width
                    height: Math.min(root.laneLineH * 0.9, parent.height * 0.4)
                    visible: readStrip.readOverflow
                    gradient: Gradient {
                        GradientStop { position: 0; color: Qt.rgba(readStrip.color.r, readStrip.color.g, readStrip.color.b, 0) }
                        GradientStop { position: 1; color: readStrip.color }
                    }
                }
            }
        }

        // The vote bar when the majority agree: one segment per item, segment width by engine count; click to expand (keyboard: ↓). It disappears once expanded
        Item {
            id: voteBar
            objectName: "voteBar"
            visible: root.compact
            x: root.cardPad
            y: root.headH + root.recordBlockH + root.choiceBodyH + 8
            width: multi.width - 2 * root.cardPad
            height: root.compactBarH - 8
            Accessible.role: Accessible.Button
            Accessible.name: root.compact ? root.choiceData.votes + " 路一致，另有 " + (root.choiceData.rows.length - 1) + " 种结果，点击展开" : ""
            Row {
                id: voteRow
                spacing: 3
                height: 10
                anchors.verticalCenter: parent.verticalCenter
                width: parent.width - voteMore.implicitWidth - 12
                Repeater {
                    model: root.compact ? root.choiceData.rows : []
                    delegate: Rectangle {
                        required property int index
                        required property var modelData
                        readonly property real share: modelData.ids.length / Math.max(1, root.choiceData !== null ? root.choiceData.total : 1)
                        width: Math.max(6, (voteRow.width - 3 * ((root.choiceData !== null ? root.choiceData.rows.length : 1) - 1)) * share)
                        height: voteRow.height
                        radius: 3
                        color: Qt.rgba(Qt.color(modelData.color).r, Qt.color(modelData.color).g, Qt.color(modelData.color).b, index === 0 ? 0.9 : 0.4)
                    }
                }
            }
            Text {
                id: voteMore
                anchors.right: parent.right
                anchors.verticalCenter: parent.verticalCenter
                text: root.compact ? "另 " + (root.choiceData.rows.length - 1) + " 种" : ""
                color: voteMa.containsMouse ? root.paper : root.vmute
                font.family: root.pal.family; font.pixelSize: 11; font.weight: Font.Medium
            }
            MouseArea {
                id: voteMa
                anchors.fill: parent
                hoverEnabled: true
                cursorShape: Qt.PointingHandCursor
                onClicked: root.engaged = true
            }
        }

        // Only movement counts, so a card that appears under a resting pointer keeps its countdown.
        HoverHandler {
            id: cardHover
            property var from: null
            enabled: root.choiceOn
            onHoveredChanged: from = null
            onPointChanged: {
                if (!hovered) return
                var at = point.scenePosition
                if (from === null) from = Qt.point(at.x, at.y)
                else if (Math.abs(at.x - from.x) + Math.abs(at.y - from.y) > 6) root.holdCountdown()
            }
        }

        // Footer: key hints (keys are handled by the frontend; this only tells the user how to press them) and "都不使用 Esc" (none, Esc)
        Item {
            id: mFoot
            visible: root.choiceOn
            x: root.cardPad
            y: Math.max(root.multiBoxH, multi.height) - 48   // rides the edge while shrinking; waits below it while growing
            width: multi.width - 2 * root.cardPad
            height: 40
            Row {
                anchors.verticalCenter: parent.verticalCenter
                spacing: 16
                Repeater {
                    model: !root.choiceOn ? [] : root.compact
                        ? [ { k: "Enter", t: "确认" }, { k: "↓", t: "看另外 " + (root.choiceData.rows.length - 1) + " 种" } ]
                        : root.forkOn ? [ { k: "←→ 1-9", t: "换分歧" }, { k: "↑ ↓", t: "换读法" }, { k: "Tab", t: "换整句" } ]
                        : [ { k: root.keyLabel, t: "选择" }, { k: "↑ ↓", t: "切换" }, { k: "Enter", t: "确认" } ]
                    delegate: Row {
                        required property var modelData
                        spacing: 6
                        Rectangle {
                            width: keyLbl.implicitWidth + 12; height: 18; radius: 5
                            color: root.wash(0.1)
                            anchors.verticalCenter: parent.verticalCenter
                            Text { id: keyLbl; anchors.centerIn: parent; text: modelData.k; color: root.paper; font.family: root.pal.family; font.pixelSize: 11; font.weight: Font.Medium }
                        }
                        Text { text: modelData.t; color: root.vmute; font.family: root.pal.family; font.pixelSize: 12; anchors.verticalCenter: parent.verticalCenter }
                    }
                }
            }
            Rectangle {
                id: cancelBtn
                anchors.right: parent.right
                anchors.verticalCenter: parent.verticalCenter
                width: cancelRow.implicitWidth + 20
                height: 28
                radius: 8
                color: root.wash(cancelMa.containsMouse ? 0.14 : 0.05)
                objectName: "choiceCancel"
                Accessible.role: Accessible.Button
                Accessible.name: "都不使用"
                Accessible.onPressAction: ui.choiceCancel()
                MouseArea {
                    id: cancelMa
                    anchors.fill: parent
                    hoverEnabled: true
                    cursorShape: Qt.PointingHandCursor
                    onClicked: ui.choiceCancel()
                }
                Row {
                    id: cancelRow
                    anchors.centerIn: parent
                    spacing: 8
                    Text { text: "都不使用"; color: root.paper; font.family: root.pal.family; font.pixelSize: 12; anchors.verticalCenter: parent.verticalCenter }
                    Rectangle {
                        width: escLbl.implicitWidth + 10; height: 16; radius: 4
                        color: root.wash(0.1)
                        anchors.verticalCenter: parent.verticalCenter
                        Text { id: escLbl; anchors.centerIn: parent; text: "Esc"; color: root.vmute; font.family: root.pal.family; font.pixelSize: 10; font.weight: Font.Medium }
                    }
                }
            }
        }

        Rectangle {   // Fork view: commit the sentence as it reads now
            id: forkCommitBtn
            objectName: "forkCommit"
            visible: root.forkOn
            x: root.cardPad + cancelBtn.x - width - 8
            y: mFoot.y + (mFoot.height - height) / 2
            width: commitLbl.implicitWidth + 22; height: 28; radius: 8
            color: commitMa.containsMouse ? Qt.lighter(root.good, 1.15) : root.good
            Accessible.role: Accessible.Button
            Accessible.name: "上屏"
            Text { id: commitLbl; anchors.centerIn: parent; text: "上屏 ↵"; color: root.ink; font.family: root.pal.family; font.pixelSize: 12; font.weight: Font.Bold }
            MouseArea {
                id: commitMa
                anchors.fill: parent
                hoverEnabled: true
                cursorShape: Qt.PointingHandCursor
                onClicked: ui.choicePickText(root.clampHl(root.choiceData.highlight), forkView.sentence, forkView.flag("suffix"), forkView.flag("translate"), forkView.marksOf(forkView.picks))
            }
        }

        Rectangle {   // Fork view: commit what most engines read at every fork
            objectName: "forkRecommend"
            visible: root.forkOn
            x: root.cardPad + cancelBtn.x - width - 8 - forkCommitBtn.width - 8
            y: forkCommitBtn.y
            width: recommendLbl.implicitWidth + 22; height: 28; radius: 8
            color: root.wash(recommendMa.containsMouse ? 0.14 : 0.05)
            border.width: 1
            border.color: root.good
            Accessible.role: Accessible.Button
            Accessible.name: "推荐路线上屏"
            Accessible.onPressAction: recommendMa.commit()
            Text { id: recommendLbl; anchors.centerIn: parent; text: "推荐路线"; color: root.good; font.family: root.pal.family; font.pixelSize: 12; font.weight: Font.Bold }
            MouseArea {
                id: recommendMa
                function commit() { ui.choicePickText(root.clampHl(root.choiceData.highlight), forkView.recommended, forkView.flag("suffix"), forkView.flag("translate"), forkView.marksOf(forkView.recommendedPicks)) }
                anchors.fill: parent
                hoverEnabled: true
                cursorShape: Qt.PointingHandCursor
                onContainsMouseChanged: forkView.previewing = containsMouse
                onClicked: commit()
            }
        }

        // A selection frame slides across the rows: smoothly moves when the highlight changes row
        Rectangle {
            id: sel
            property var target: null
            function retarget() { target = (root.choiceOn && choiceRep.count > 0) ? choiceRep.itemAt(root.clampHl(root.choiceData.highlight)) : null }
            visible: target !== null && !root.forkOn
            x: target ? choiceCol.x + target.x : 0
            y: target ? choiceCol.y + target.y : 0
            width: target ? target.width : 0
            height: target ? target.height : 0
            radius: 12
            color: Qt.rgba(root.good.r, root.good.g, root.good.b, 0.07)
            border.width: 1.5
            border.color: root.good
            Behavior on x { enabled: root.multiShown && !root.calm; NumberAnimation { duration: root.dur(170); easing.type: Easing.OutCubic } }
            Behavior on y { enabled: root.multiShown && !root.calm; NumberAnimation { duration: root.dur(170); easing.type: Easing.OutCubic } }
            Behavior on width { enabled: root.multiShown && !root.calm; NumberAnimation { duration: root.dur(170); easing.type: Easing.OutCubic } }
            Behavior on height { enabled: root.multiShown && !root.calm; NumberAnimation { duration: root.dur(170); easing.type: Easing.OutCubic } }
        }
        Connections { target: root; function onChoiceDataChanged() { Qt.callLater(sel.retarget) } }
    }
    function clampHl(h) { var n = choiceOn ? choiceData.rows.length : 0; return Math.max(0, Math.min(isNaN(h) ? 0 : h, n - 1)) }

    // ================= Capability status notices =================
    Rectangle {
        visible: root.noticeShown
        x: root.voiceShown || root.multiShown ? (root.width - width) / 2 : root.shadowPad
        y: root.multiShown ? root.multiBoxH + 2 * root.vpad
         : root.voiceShown ? root.voiceBoxH + 2 * root.vpad : root.shadowPad + (root.cardShown ? (root.placeAbove ? root.cardMaxH : root.panelH) + 12 : 0)
        width: 360
        height: noticeText.implicitHeight + 20
        radius: 10
        color: root.pal.dark ? "#4a3b1f" : "#fff4d6"
        Text {
            id: noticeText
            x: 12
            y: 10
            width: parent.width - 24
            text: ui.noticeText
            color: root.pal.dark ? "#f6d38b" : "#7a5a00"
            font.family: root.pal.family
            font.pixelSize: 14
            wrapMode: Text.Wrap
        }
    }
}
