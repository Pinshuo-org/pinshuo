import QtQuick
import pinshuo.ui

// 候选卡片、语音胶囊和状态提示。内容全部来自 UiBridge 的属性(Rust 一侧由界面协议的 Scene 算出)。
//
// 视觉和动效取自台阶输入法(taijie-candidates、taijie-voice-hud),对照清单见 docs/ui-parity-taijie.md:
//   - 配色、字体、动画速度跟随系统(ui.theme,Rust 一侧 theme.rs 从 kdeglobals 和 fcitx5 的 classicui.conf 算出);
//   - 候选卡片:弹簧入场、行逐个错开出现、数字徽标和"空格"标签、预编辑字母逐个升入、累计行里待确认的词加下划线、高亮方块弹簧移动;
//   - 语音:深色胶囊(圆点、两圈光环、7 根条随音量跳动)、入场弹簧、完成时绿色对勾和扩散环、没听清时抖动;
//   - 多拼音后端(决策 0009、0014):候选行右侧的圆点矩阵(每个引擎固定一列:实心给出、空心没给出、短横已退出)、第一项的"优选"标签
//     (主引擎的第一项,或多数一致)、底部的引擎条(高亮哪一行,给出它的引擎就亮;引擎中途退出时芯片抖一下)。单后端时不出现;
//   - 多引擎(决策 0007):每个引擎一条通道,结果不一致时是选择卡(编号、差异标注、折叠、倒计时细条、按键提示),
//     视觉取自台阶 taijie-voice-hud 的 DUAL_* 通道和挑选窗。只有一个引擎时不出现,胶囊照旧。
// 窗口:覆盖层模式下(ui.overlayMode 非 0)不抢焦点、置顶、点击穿透,并按光标、系统候选窗(Wayland)或回退位置摆放。
// 窗口大小只随"哪块面板在显示"变,不随动画变:动画只在窗口里面发生,免得每一帧都让合成器改一次窗口大小。
Window {
    id: root
    objectName: "pinshuoOverlay"

    // ---- 外观 ----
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

    // ---- 候选卡片的尺寸(随字号) ----
    readonly property real fs: pal.fontPx
    readonly property real pad: 8
    readonly property real rowH: Math.round(fs * 2)
    readonly property real rowGap: 2
    readonly property real preH: Math.round(fs * 1.5)
    readonly property real gap: 6
    readonly property int maxRows: 5
    readonly property real footH: Math.round(fs * 1.3)
    readonly property int accMaxLines: 2
    readonly property real accLineH: Math.round(fs * 1.5)
    readonly property real accGap: 8
    readonly property real shadowPad: 14          // 窗口比卡片四周各大这么多,留给阴影
    readonly property real cardMaxW: 560
    // 候选文字太长一行放不下时换行,把全部内容显示出来。每个多出来的行加一个 candLineH。
    // 窗口按最大高度开(摆放和上下翻转只看 cardMaxH):cardMaxH 只在真有换行时才加高(layExtra 行,带保持,快打字时不抖),
    // 没有换行时和以前一样,短候选不会因为预留了换行的高度而被翻到光标上方。
    // 所有行加起来最多多出 extraLinesMax 行,单个候选最多 rowMaxLines 行(再长才用省略号);多出来的行先给高亮的候选,再按顺序给其余的。
    readonly property real candLineH: Math.round(fs * 1.35)
    readonly property int extraLinesMax: 8
    readonly property int rowMaxLines: 9
    readonly property real cardMaxH: pad * 2 + accMaxLines * accLineH + accGap + preH + gap + maxRows * rowH + (maxRows - 1) * rowGap + layExtra * candLineH + footH

    // ---- 候选卡片的状态 ----
    property bool cardShown: false              // 卡片还在屏幕上(含离场前的停留)
    property var cands: []
    // 面板输入(分段条)里,光标所在段刚被改过、新结果还没回来时,前端继续画上一页候选(核心里的 hold_page),
    // 免得卡片和系统候选窗缩成一行再长回五行、每个键晃一次;旧页立即禁点,新结果一到原地换(决策 0046)。
    // 前端没替我们留(候选页是空的)时,卡片自己也留一页。
    property bool candsStale: false
    // 只在连续等待超过一小段时间后调暗,避免每个键都让整页忽明忽暗。
    property bool dimStaleCands: false
    onCandsStaleChanged: {
        if (candsStale) staleDelay.start()
        else { staleDelay.stop(); dimStaleCands = false }
    }
    Timer { id: staleDelay; interval: 150; onTriggered: root.dimStaleCands = true }
    property int hlIdx: 0
    property int pageNo: 1
    property int pageTotal: 1
    property bool strip: false                  // 词与词之间:只剩累计行
    property string acc: ""                     // 本轮已上屏的文字
    property string lastCommit: ""              // 最新上屏的一段:从强调色落回文字色
    property real fresh: 0                      // 刚上屏时为 1,降到 0
    property int pickIdx: -1
    property bool entering: false               // 一轮输入的头半秒:入场动画
    property real appear: 0                     // 0 隐藏 .. 1 显示(入场时弹簧会超过 1)
    property real lift: 0                       // 离场位移:确认上浮,取消下沉
    property bool leaveConfirmed: false
    property var widths: [0, 0, 0, 0, 0]
    property real maxRowW: 0
    property var natLines: [1, 1, 1, 1, 1]      // 每行的候选文字按自己的宽度排,需要几行(各行自己量好报上来)
    property var rowHs: [0, 0, 0, 0, 0]         // 每行此刻的高度(各行报上来;不在场的行是 0)
    function setNatLines(i, n) { if (natLines[i] === n) return; var a = natLines.slice(); a[i] = n; natLines = a }
    function setRowH(i, h) { if (rowHs[i] === h) return; var a = rowHs.slice(); a[i] = h; rowHs = a }
    // 每行分到几行:高亮的先拿,再按顺序;多出来的行总数不超过 extraLinesMax。
    readonly property var rowAlloc: {
        var out = [1, 1, 1, 1, 1]
        if (segMode) return out                 // 面板输入:卡片大小固定,长候选用省略号,不换行加高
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
    // 每行上沿相对第一行上沿的距离
    readonly property var rowTops: {
        var out = [], y = 0
        for (var i = 0; i < maxRows; ++i) { out.push(y); y += rowHeightOf(i) + rowGap }
        return out
    }

    // ---- 流式分段输入的分段条(决策 0021) ----
    // 每段 { text, resolved, focused }。非空时预编辑那一行换成一排段,点一段把光标移过去,点候选行选它;窗口因此接收鼠标。
    property var cardSegs: []
    property string segsRaw: ""                 // 上一次解析的原文:没变就不重建
    // 鼠标模式:卡片出现时带着分段条就为真,直到卡片收起才复位。不跟着 segs 走,免得词间停留时窗口标志在显示中翻转(会闪)。
    property bool segMode: false
    function noteSegs() {
        const raw = ui.segments
        if (raw === segsRaw) return
        segsRaw = raw
        var next = []
        if (raw !== "") { try { next = JSON.parse(raw) } catch (e) { next = [] } }
        cardSegs = next
        syncSegModel(next)
        if (next.length > 0) segMode = true
    }
    // 分段条的格子原地更新:每个键只改变了的格子,不重建整排(重建会让整条闪一下)。
    ListModel { id: segModel }
    function syncSegModel(next) {
        while (segModel.count > next.length) segModel.remove(segModel.count - 1)
        for (var i = 0; i < next.length; ++i) {
            const it = { text: String(next[i].text), resolved: next[i].resolved === true, focused: next[i].focused === true }
            if (i >= segModel.count) { segModel.append(it); continue }
            const cur = segModel.get(i)
            if (cur.text !== it.text) segModel.setProperty(i, "text", it.text)
            if (cur.resolved !== it.resolved) segModel.setProperty(i, "resolved", it.resolved)
            if (cur.focused !== it.focused) segModel.setProperty(i, "focused", it.focused)
        }
    }

    // ---- 多拼音后端(决策 0009、0014):谁给出了哪个候选、谁在参与、首项为什么是它 ----
    // 只有 Gateway 带了至少两路时才有;单后端时这些全是空,卡片和以前一样。
    // 每路固定一列:候选行右侧的圆点矩阵和底部的引擎条用同一个顺序,所以同一个引擎在每一行都在同一列。
    property var cSrc: []                       // 与 cands 对齐,每项 { ids: [...] }
    property var pLanes: []                     // 每路一项 { id, name, color, on }
    property string lanesRaw: ""                // 上一次解析的原文:没变就不重建,免得每个键都重放动画
    property string srcRaw: ""
    property int pPref: 0                       // 0 没有,1 主引擎的第一项,2 多数一致
    property int dropSeq: 0                     // 有引擎中途退出时加一;引擎条据此抖一下
    property var dropIds: []
    property int joinSeq: 0
    property var joinIds: []
    readonly property bool multiPinyin: pLanes.length >= 2
    // 来源数与候选数对不上时 cSrc 是空的:引擎条照常画,但行里不画圆点(空心圆会被读成"没给出",那是在说谎)。
    readonly property bool hasSrc: multiPinyin && cSrc.length > 0
    readonly property real footGap: multiPinyin ? 6 : 0   // 引擎条和最后一行之间多留一点
    readonly property int activeLanes: { var n = 0; for (var i = 0; i < pLanes.length; ++i) if (pLanes[i].on) n++; return n }
    readonly property real dotD: Math.round(fs * 0.42)
    // 圆点矩阵的列宽:引擎多、字号大时,列宽先收窄(最窄 dotD + 2),保证候选文字至少还剩 minTextW,
    // 不让矩阵把文字挤成一个省略号,也不让它顶出卡片右边。
    readonly property real minTextW: Math.round(fs * 6)
    readonly property real prefReserve: 112                 // 第一行的"优选"标签最多占这么宽(定值:标签出没时列宽不跟着变)
    readonly property real rowFixedW: 12 + 24 + 10 + 14 + 12 + spaceCapW + 4 + 6   // 行里除了文字、优选标签、圆点矩阵之外固定占的宽
    readonly property real matrixBudget: cardMaxW - pad * 2 - rowFixedW - minTextW - prefReserve
    readonly property real slotW: Math.max(dotD + 2, Math.min(dotD + 8, (matrixBudget - 12) / Math.max(1, pLanes.length)))
    readonly property real matrixW: hasSrc ? pLanes.length * slotW + 12 : 0
    readonly property real spaceCapW: spaceMeasure.implicitWidth + 14
    readonly property real prefW: prefMeasure.implicitWidth + 16
    readonly property string prefLabel: pPref === 2 ? "优选 · 多数一致" : (pPref === 1 ? "优选 · 主引擎" : "")
    // 浅色卡片上,引擎的亮色(取自深色语音面板)太淡:压暗一点才有足够的对比。
    function dotTone(c) { return pal.dark ? Qt.color(c) : Qt.darker(Qt.color(c), 1.45) }
    function supports(i, id) {
        const e = i >= 0 && i < cSrc.length ? cSrc[i] : null
        return e !== null && e.ids.indexOf(id) >= 0
    }
    // 给读屏软件和快照:谁参与、谁退出。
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
        // 退出和重新加入:只在已经有一份旧的名单(同一段连续输入里)时才算,第一次出现不算。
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

    // ---- 引擎条的版式:引擎多到一行放不下时,芯片收成只剩圆点,只给"高亮候选的提供者"留名字 ----
    // 引擎条和页码共用卡片底部一行,宽度不能超过卡片(封顶 cardMaxW)。芯片的名字宽度在这里量好(不依赖卡片宽度,免得绑定成环)。
    readonly property real chipGap: 6
    readonly property real chipDotW: dotD + 16              // 只有圆点的芯片:左右各 8
    property var chipFullWs: []                             // 每路带名字时的芯片宽度,与 pLanes 对齐
    TextMetrics {
        id: chipMetrics
        font.family: root.pal.family
        font.pixelSize: Math.round(root.fs * 0.55)
        font.weight: Font.Medium                            // 按最宽的字重量,亮起时字重变大也放得下
        onFontChanged: root.noteChipWidths()                // 字体、字号换了(主题刷新)就重量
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
    // 紧凑时哪些芯片带名字:给出高亮候选的引擎,按列的顺序,放得下为止;其余只留圆点(退出的是空心虚线圆)。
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

    // ---- 版式的保持:快速打字时候选数、页数、宽度每个键都在变,卡片的外形不跟着跳 ----
    // 取"最近约一秒内的最大需求":要变大立即到位,要变小等一等(窗口翻一页才放下),
    // 所以一串快键里高度和宽度恒定,停手之后才慢慢收。词与词之间只剩累计行时同样晚一拍才收起。
    readonly property int relaxMs: 900          // 保持窗口:要变小的需求至少存活这么久
    readonly property int stripHoldMs: 700      // 词间只剩累计行:卡片晚这么久才收起
    readonly property int enterDelayMs: calm ? 0 : 80     // 第一个键到卡片开始入场之间的停留,把一串连击合成一次出场
    property int holdRows: 0
    property real holdRowsH: 0
    property real peakRowsH: 0
    property real holdFoot: 0
    property real holdW: 0
    property int peakRows: 0
    property real peakFoot: 0
    property real peakW: 0
    property bool layStrip: false               // strip 持续够久之后才为真:只管几何,内容仍按 strip 立即收起
    readonly property real footRaw: (pageTotal > 1 || multiPinyin) && !strip ? footH + footGap : 0
    function noteLayout() {
        holdRows = Math.max(holdRows, cands.length); peakRows = Math.max(peakRows, cands.length)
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
            if (root.strip && !root.layStrip) return        // 词间的停留里不放松,免得先缩一截再收起
            root.holdRows = root.peakRows; root.holdFoot = root.peakFoot; root.holdW = root.peakW; root.holdRowsH = root.peakRowsH; root.holdExtra = root.peakExtra
            root.peakRows = root.cands.length; root.peakFoot = root.footRaw; root.peakW = root.rawPanelW; root.peakRowsH = root.rowsHNow; root.peakExtra = root.extraNow
        }
    }

    readonly property int hlRow: Math.min(Math.max(0, hlIdx), Math.max(0, cands.length - 1))
    // 面板输入:候选区永远留满 maxRows 行、宽度固定 cardMaxW、底栏高度固定,卡片大小一个键都不变(决策 0046)。
    readonly property bool fixedCard: segMode && !strip
    readonly property int layRows: fixedCard ? maxRows : Math.min(maxRows, Math.max(cands.length, holdRows))
    // 候选行占的高度:在场的行按自己的高度(换行的更高),为保持数量而留的空行按单行算。
    readonly property real rowsHNow: layRows > 0 ? rowTops[layRows - 1] + rowHeightOf(layRows - 1) : 0
    readonly property real rowsH: layStrip ? rowsHNow : Math.max(rowsHNow, holdRowsH)
    // 待确认的词:高亮候选,空格会把它接到累计行后面。累计行里有字之后才显示(第一个词有自己的行)。
    readonly property string pendingText: (acc.length > 0 && !strip && pickIdx < 0 && cands.length > 0) ? cands[hlRow] : ""
    readonly property real accVpH: acc.length > 0 ? accLineH * Math.min(Math.max(accText.lineCount, 1), accMaxLines) : 0
    property real accBlock: acc.length > 0 ? accVpH + (layStrip ? 0 : accGap) : 0
    Behavior on accBlock { enabled: root.cardShown && !root.calm; NumberAnimation { duration: root.dur(240); easing.type: Easing.OutCubic } }
    readonly property real preBlock: layStrip ? 0 : preH + (layRows > 0 ? gap + rowsH : 0)
    readonly property real footTop: pad + accBlock + preBlock
    readonly property real preW: (cardSegs.length > 0 ? segRow.width : preRow.width) + 30
    readonly property real accW: acc.length > 0 ? accMeasure.implicitWidth + 24 : 0
    // 紧凑时引擎条占满一行(宽度定值,高亮换了、名字换了位置,卡片也不跟着伸缩)
    readonly property real footW: multiPinyin && !strip ? (chipsCompact ? cardMaxW - pad * 2 : chipsFullSum + 24 + pageReserve) : 0
    readonly property real rawPanelW: Math.min(cardMaxW, Math.max(240, Math.max(maxRowW, preW, accW, footW) + pad * 2))
    readonly property real panelW: fixedCard ? cardMaxW : Math.min(cardMaxW, Math.max(rawPanelW, layStrip ? 0 : holdW))
    readonly property real panelH: footTop + pad + (fixedCard ? footH : (layStrip ? 0 : Math.max(footRaw, holdFoot)))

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

    // 卡片宽度:变宽时立即到位。动画中的卡片比目标窄,候选行的省略号会短暂出现再消失,看上去就是闪;
    // 另外弹簧会冲过头再回来,每次按键都抖一下。变窄时用不过冲的缓出,文字本来就比卡片短,不会被截。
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

    // ---- 候选卡片的流程(与台阶的 update/apply/leave 对应) ----
    // 一个带卡片的 Scene:取消离场,换内容;第一次出现时播入场。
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
        // 只有光标所在的那一格还在等结果才留旧页;结果回来了但确实没有候选,就如实空着。
        var focusedPending = false
        if (ui.segments !== "") {
            try { const chips = JSON.parse(ui.segments); for (var k = 0; k < chips.length; ++k) if (chips[k].focused === true && chips[k].resolved !== true) focusedPending = true } catch (e) {}
        }
        const holdPage = !opening && incoming.length === 0 && cands.length > 0 && focusedPending && ui.preedit !== ""
        if (!holdPage) {
            cands = incoming
            hlIdx = ui.highlight; pageNo = ui.pageIndex + 1; pageTotal = Math.max(1, ui.pageCount)
        }
        // 前端在等结果时继续画上一页(核心里的 hold_page),这里按"光标那一格在等结果"调暗它,不让点。
        candsStale = focusedPending && cands.length > 0
        pPref = ui.pinyinPreferred
        noteLanes()
        noteSegs()
        strip = ui.preedit === "" && cands.length === 0 && ui.runText !== ""
        if (ui.picked >= 0) pickIdx = ui.picked
        // 累计行变长且以旧的开头:新增的一段是刚上屏的,染强调色再落回去。
        var next = ui.runText
        if (next.length > acc.length && next.indexOf(acc) === 0) {
            lastCommit = next.slice(acc.length)
            if (calm) fresh = 0; else freshAnim.restart()
        } else if (next.length === 0) {
            lastCommit = ""; freshAnim.stop(); fresh = 0
        }
        acc = next
        noteLayout()
        if (calm) { enterAnim.stop(); appear = 1 }
        else if (opening) enterDelay.restart()          // 第一个键:停一拍再入场,一串连击只出一次场
        else if (appear < 0.999 && !enterDelay.running) enterAnim.restart()   // 已经落定:打字不重播入场;离场到一半被打断:立刻回来
    }
    // 一个没有卡片的 Scene:按离场方式离开。
    function cardGone() {
        if (!cardShown) return
        if (ui.exitImmediate) { closeNow(); return }
        if (exitAnim.running) return
        if (lingerTimer.running) return
        leaveConfirmed = acc.length > 0
        if (acc.length > 0) { cands = []; candsStale = false; hlIdx = 0; pageNo = 1; pageTotal = 1; pickIdx = -1; preModel.clear(); clearLanes(); cardSegs = []; syncSegModel([]); segsRaw = ""; strip = true; lingerTimer.interval = 1500 }
        else lingerTimer.interval = 480      // 取消或单字上屏:多停一拍,下一个键来得及接住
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
        cands = []; pickIdx = -1; lift = 0; appear = 0; preModel.clear(); clearLanes()
        cardSegs = []; syncSegModel([]); segsRaw = ""; segMode = false
        candsStale = false
        latch = null; latchFrozen = false; latchSettle.stop()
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

    // ---- 语音胶囊 ----
    readonly property color ink: "#17191d"
    readonly property color paper: "#f2f0ea"
    readonly property color vmute: "#a9a79f"
    readonly property color live: "#ffffff"
    readonly property color good: "#6ee0a0"
    readonly property color warn: "#ffc266"       // 校验时被替换的草稿字

    property bool voiceShown: false
    property string vPhase: "idle"              // idle | listen | release | verify | done | fail
    property string heard: ""
    property string failLabel: "没听清"
    property real vAppear: 0
    property real energy: 0                     // 识别文字更新时踢到 1,再衰减
    property real t: 0                          // 秒,驱动条形
    property real shake: 0
    property real checkProgress: 0
    readonly property int sizeIdx: Math.max(0, Math.min(2, ui.voiceSize))
    // 语音面板的位置:设置里选的(1 上中、2 居中、3 下中,0 是没选);没选就用前端 Appearance 的回退位置。
    readonly property int voicePlace: ui.voicePosition !== 0 ? ui.voicePosition : ui.fallbackPosition
    readonly property bool big: sizeIdx > 0
    readonly property real txtPx: [15, 22, 30][sizeIdx]
    readonly property int maxLines: [1, 3, 6][sizeIdx]
    readonly property real lineH: Math.round(txtPx * 1.45)
    readonly property real cardW: Math.min([0, 560, 820][sizeIdx], Math.max(Screen.width, 480) - 64)
    readonly property real cardPad: 24
    readonly property real headH: 52
    readonly property real cardFoot: 22
    readonly property real vpad: 24             // 语音窗口四周留给阴影的边
    readonly property bool recording: vPhase === "listen"
    readonly property bool working: vPhase === "release"
    readonly property bool finished: vPhase === "done"
    // 校验:说话时的草稿拿去和引擎最终给出的文字对比。segs: [["eq"|"chg", 草稿部分, 最终部分], ...]。vp 从 0 走到 1:
    //   0 到 sweepEnd  一束光扫过草稿(没有改动时占满全程)
    //   到 0.62        被改的草稿字变琥珀色并加删除线
    //   0.62 到 1      换成最终文字,新字先发绿再落回文字色
    property var segs: []
    property int changes: 0
    property string finalText: ""
    property bool verified: false               // 屏幕上这段文字做过校验
    property real vp: 0
    readonly property bool verifying: vPhase === "verify"
    readonly property real sweepEnd: changes > 0 ? 0.28 : 1
    readonly property real sweepP: Math.min(1, vp / sweepEnd)
    readonly property bool swapped: changes > 0 && vp >= 0.62
    readonly property string verdict: changes > 0 ? "已校正 " + changes + " 处" : "已校验"
    readonly property int vdur: calm ? (changes > 0 ? 900 : 300) : dur(changes > 0 ? 1100 : 420)
    readonly property string stateLabel: vPhase === "listen" ? "聆听中" : vPhase === "release" ? "识别中"
                                         : vPhase === "verify" ? (swapped ? verdict : "校验中")
                                         : vPhase === "done" ? (verified ? verdict : "已输入") : vPhase === "fail" ? failLabel : ""
    // 卡片在宣布结果时还开着,让人读得到改过的文字;小胶囊回到标签
    readonly property bool showText: heard.length > 0 && (vPhase === "listen" || vPhase === "release" || vPhase === "verify" || (vPhase === "done" && verified && big))
    readonly property bool bigText: big && showText
    readonly property string shownPlain: verifying && swapped ? finalText : heard
    readonly property string labelText: showText && !big ? shownPlain : stateLabel
    function tint(c, f) { return Qt.rgba(paper.r + (c.r - paper.r) * f, paper.g + (c.g - paper.g) * f, paper.b + (c.b - paper.b) * f, 1) }
    // 当前校验阶段的文字(样式文本)
    readonly property string verifyHtml: {
        if (!verifying) return ""
        var out = "", p = vp
        var struck = Math.min(1, Math.max(0, (p - sweepEnd) / 0.08))                  // 琥珀色淡入
        var glow = Math.pow(1 - Math.min(1, Math.max(0, (p - 0.62) / 0.38)), 2)       // 绿色落回文字色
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
    // 窗口按"这个档位最大的样子"定大小,胶囊在里面生长。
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
        heard = finalText                      // 卡片里现在是改好的文字
        vPhase = "done"; checkAnim.restart(); burst.restart()
        holdTimer.interval = dur(changes > 0 ? 1300 : 800); holdTimer.restart()
    }
    function applyVoice() {
        var phase = ui.voicePhase
        if (phase === 3 && ui.voiceOutcome === 3) { closeVoiceOrExit(true); return }   // 取消:直接离场,不显示文字
        if (phase === 1 || phase === 2) {
            if (vPhase === "verify" || vPhase === "done") resetVerify()
            vPhase = phase === 1 ? "listen" : "release"
            if (ui.voiceDraft !== heard) { heard = ui.voiceDraft; kick() }
            showVoice()
        } else if (phase === 3) {
            if (ui.voiceOutcome === 1) {
                if (vPhase === "verify" || vPhase === "done") return      // 已经在校验或已经完成:不重播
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
    // 语音面板从 Scene 里消失:完成和失败的提示停留一会儿(定时器管),其余的离场。
    function voiceGone() {
        if (!voiceShown) return
        if (ui.exitImmediate) { closeVoice(); return }
        if (vPhase === "verify") return                       // 校验动画自己走完(finishVerify 起停留定时器)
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
    NumberAnimation { id: verifyAnim; target: root; property: "vp"; from: 0; to: 1; duration: root.vdur; onFinished: root.finishVerify() }
    SpringAnimation { id: vEnter; target: root; property: "vAppear"; to: 1; spring: 3.4; damping: 0.26; epsilon: 0.002; modulus: 0 }
    NumberAnimation { id: vExit; target: root; property: "vAppear"; to: 0; duration: root.dur(220); easing.type: Easing.InCubic; onStopped: if (root.vAppear <= 0.001) root.closeVoice() }
    NumberAnimation { id: energyAnim; target: root; property: "energy"; to: 0; duration: root.dur(900); easing.type: Easing.OutCubic }
    NumberAnimation { id: shakeAnim; target: root; property: "shake"; from: 1; to: 0; duration: root.dur(520); easing.type: Easing.OutQuad }
    NumberAnimation { id: checkAnim; target: root; property: "checkProgress"; from: 0; to: 1; duration: root.dur(300); easing.type: Easing.OutCubic }
    FrameAnimation { running: root.voiceShown && !root.calm; onTriggered: root.t += frameTime }

    // ---- 窗口 ----
    readonly property bool noticeShown: ui.noticeVisible
    // 窗口晚一拍再映射:显示的那一刻窗口大小和位置的绑定还没全部更新,按旧大小映射的 layer-shell 表面会被截成一条。
    property bool mapped: false
    readonly property bool wantVisible: cardShown || voiceShown || noticeShown || multiShown
    onWantVisibleChanged: Qt.callLater(function () { root.mapped = root.wantVisible })
    visible: mapped
    width: multiShown ? multiW + 2 * vpad : voiceShown ? voiceBoxW + 2 * vpad : (cardShown ? cardMaxW : 360) + 2 * shadowPad
    height: multiShown ? multiBoxH + 2 * vpad + (noticeShown ? 72 : 0)
          : voiceShown ? voiceBoxH + 2 * vpad + (noticeShown ? 72 : 0)
          : (cardShown ? cardMaxH + (noticeShown ? 12 : 0) : 0) + (noticeShown ? 60 : 0) + 2 * shadowPad
    color: "transparent"
    // 覆盖层模式(0 普通窗口,1 layer-shell,2 X11):不抢焦点、点击穿透。选择卡出现、对比面板里有通道已有文字、候选卡带分段条时例外:窗口接收鼠标,可以点选。
    // X11 上再绕过窗口管理器,否则它会给窗口加边框、焦点和位置策略。layer-shell 的层和键盘交互在 C++ 薄壳里设。
    flags: Qt.FramelessWindowHint | Qt.WindowStaysOnTopHint | Qt.WindowDoesNotAcceptFocus
           | (ui.overlayMode !== 0 && !(root.multiShown && root.choiceOn) && !(root.multiShown && root.lanePickable) && !root.segMode ? Qt.WindowTransparentForInput : 0)
           | (ui.overlayMode === 2 ? Qt.X11BypassWindowManagerHint : (ui.overlayMode === 0 || ui.overlayMode === 3 ? Qt.Tool : 0))

    // ---- 摆放 ----
    // 返回窗口左上角的全局逻辑坐标。
    //   候选卡片:有光标,内容左缘在光标左缘左 6 像素,放在光标下方,放不下翻到上方;
    //             没有光标但知道系统候选窗的位置(Wayland + KWin),跟着它;都夹进所在屏幕(留 8 像素边)。
    //   语音胶囊:水平居中;垂直按回退位置:上中(默认,距顶 12% 屏高、至少 36 像素,向下生长)、中、下中(距底 36 像素,向上生长)。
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
    // 语音面板偏好的屏幕(设置里的屏幕偏好,选第一个连着的);没有偏好或都没连着是 null。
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
        const p = cardPlan()
        return Qt.point(Math.round(p.x) - shadowPad, Math.round(p.y) - shadowPad)
    }
    // ---- 面板输入(分段条)时卡片不跟光标(决策 0046) ----
    // 卡片本来摆在系统候选窗的位置上,候选窗又跟着应用里预编辑的光标走。面板输入的预编辑是汉字和字母混排,每个键光标都往右挪、
    // 结果回来候选窗高度又变,KWin 就在光标上方和下方来回翻它(实测:每个键 y 在光标下方和上方之间翻两三次),卡片跟着翻。
    // 面板输入时卡片是一块独立的输入区域,不读候选窗的位置,只取它在哪块屏幕上:放在这块屏的下半部分,左缘固定在按最大宽度居中的位置,
    // 一段组合里不动。系统候选窗仍然画着、被透明化,只是不再决定卡片的位置。
    // 试验:面板输入的卡片也跟光标(卡片大小已固定,看抖不抖)。为真时 cardPlan 不走 fixedPlan。
    readonly property bool panelFollowsCaret: true
    function fixedPlan(s) {
        const edge = 8
        const x = s.virtualX + (s.width - cardMaxW) / 2
        const y = Math.min(s.virtualY + s.height * 0.55, s.virtualY + s.height - cardMaxH - 64)
        return { x: x, y: Math.max(s.virtualY + edge, y), above: false }
    }

    // 候选卡片的摆放:返回卡片(不含阴影边)左上角的全局坐标,以及卡片是不是在光标上方。
    // 窗口是按整张卡片的最大高度开的,所以摆放只看 cardMaxH,不看当前有几行:
    //   - 上下翻转的判断不随候选数、预编辑长短抖动(否则贴近屏幕下沿时每次按键都可能在光标上下跳一次);
    //   - 卡片在光标上方时,卡片贴着窗口下沿(panel.y 里按动画中的高度算),窗口本身不动,只有卡片在窗口里长高或缩短。
    // 面板输入跟光标,但一段组合里只在开头(入场的头半秒、系统候选窗的位置报到之前)跟,之后定住(锁定位置 latch):
    // 实测内容一多,系统候选窗每个键都在光标上下翻、被屏幕边缘挤得横向跳,卡片跟着它每个键跳一次(靠屏幕边缘时最明显)。
    property var latch: null
    property bool latchFrozen: false
    function updateLatch() {
        if (!segMode || !panelFollowsCaret) { latch = null; latchFrozen = false; latchSettle.stop(); return }
        if (latchFrozen) return
        latch = livePlan
        if ((ui.caretKnown || ui.popupKnown) && !latchSettle.running) latchSettle.start()
    }
    // 第一份位置报告到了之后再多跟 220 毫秒(头一两个键,候选窗还小、没被挤到翻来翻去;旧位置也来得及被新位置换掉),然后定住。
    Timer { id: latchSettle; interval: 220; onTriggered: root.latchFrozen = true }
    readonly property var livePlan: livePlanCalc()
    onLivePlanChanged: updateLatch()
    onSegModeChanged: updateLatch()
    function cardPlan() { return (segMode && panelFollowsCaret && latch) ? latch : livePlan }
    function livePlanCalc() {
        const screens = Qt.application.screens
        if (screens.length === 0) return { x: 40, y: 40, above: false }
        const edge = 8
        const cw = panelW
        const ch = cardMaxH
        let px, py, s, above = false
        if (segMode && !panelFollowsCaret) {
            // 面板输入:不跟光标(见 fixedPlan)。
            const fs = screenNamed(ui.popupOutput) || screenNamed(ui.outputName) || screenAt(ui.caretX, ui.caretY) || screenAt(ui.popupX, ui.popupY) || screens[0]
            const f = fixedPlan(fs)
            return { x: clamp(f.x, fs.virtualX + edge, fs.virtualX + fs.width - cw - edge), y: clamp(f.y, fs.virtualY + edge, fs.virtualY + fs.height - ch - edge), above: false }
        }
        if (ui.caretKnown) {
            s = screenNamed(ui.outputName) || screenAt(ui.caretX, ui.caretY) || screens[0]
            px = ui.caretX
            py = ui.caretY + ui.caretH + 6
            if (py + ch > s.virtualY + s.height - edge) { py = ui.caretY - 6 - ch; above = true }
        } else if (ui.popupKnown) {
            // KWin 把系统候选窗放在光标下方;下方放不下时放在上方。卡片比候选窗高(累计行、页脚),
            // 所以先试 KWin 选的那一侧,放不下再试另一侧(光标高度没有报告,按 24 估计),最后夹进屏幕。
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
        // 内容左缘在光标左缘左 6 像素(只在有光标或候选窗位置时),夹进屏幕。
        if (ui.caretKnown || ui.popupKnown) px -= 6
        px = clamp(px, s.virtualX + edge, s.virtualX + s.width - cw - edge)
        py = clamp(py, s.virtualY + edge, s.virtualY + s.height - ch - edge)
        return { x: px, y: py, above: above }
    }
    readonly property bool placeAbove: cardShown && !voiceShown && cardPlan().above
    readonly property point target: targetPosition()
    // 光标移动时窗口滑行(入场时不滑,减弱动效时不滑);语音胶囊不滑。
    // 用赋值而不是绑定:绑定一旦被动画或赋值打断就不再跟随,所以每次 target 变了都显式写入。
    property real wx: 0
    property real wy: 0
    // 换屏幕时不滑行:滑行的中间位置会反复跨过屏幕边界,layer-shell 每次都要把表面收起再换输出,最后一次位置会丢。
    property bool slideOk: true
    function sameScreen(a, b) {
        const sa = screenAt(a.x + 1, a.y + 1), sb = screenAt(b.x + 1, b.y + 1)
        return sa !== null && sb !== null && sa.name === sb.name
    }
    Behavior on wx { enabled: root.visible && root.slideOk && !root.calm && !root.entering && !root.voiceShown; NumberAnimation { duration: 150; easing.type: Easing.OutExpo } }
    Behavior on wy { enabled: root.visible && root.slideOk && !root.calm && !root.entering && !root.voiceShown; NumberAnimation { duration: 150; easing.type: Easing.OutExpo } }
    onTargetChanged: { slideOk = sameScreen(Qt.point(wx, wy), target); wx = target.x; wy = target.y }
    // x 和 y 总是一起变:合并成一次 placeWindow,否则会出现"新 x、旧 y"的中间位置,
    // 那个位置可能落在另一块屏幕上,layer-shell 先换输出,真正的位置就被盖掉了。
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
        function onSceneSeqChanged() {
            if (ui.voiceVisible) root.applyVoice(); else root.voiceGone()
            if (root.multiWanted) root.applyMulti(); else root.leaveMulti()
            if (ui.cardVisible) root.applyCard(); else root.cardGone()
            if (ui.snapshotDir !== "" && root.wantVisible)
                snapshotTimer.restart()
        }
    }

    // 快照:等动画基本落定再截图(语音的"完成"只停留 0.9 秒,不能等更久)。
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

    // 软阴影:几层半透明圆角矩形叠出来。不用 MultiEffect,因为它需要着色器,
    // 软件渲染(远程桌面、虚拟机、没有 GPU)下整块内容会消失。
    component Shadow: Item {
        property real radiusOf: 16
        property real alphaEach: 0.05
        property int layers: 5          // 层数和每层外扩的像素:语音面板用更多更薄的层,边缘落得更柔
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

    // ================= 候选卡片 =================
    Rectangle {
        id: panel
        visible: root.cardShown && !root.voiceShown
        x: root.shadowPad
        y: root.shadowPad + (root.placeAbove ? root.cardMaxH - height : 0) + (1 - root.appear) * 14 + root.lift
        width: root.panelW          // 初始绑定;之后由 onPanelWChanged 接管(变宽立即到位,变窄才缓动)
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

        // 累计行:本轮已上屏的文字,然后是高亮候选加下划线(还没确认的部分);超过 2 行时最旧的一行向上滚出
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
        Text {   // 量累计行的单行宽度:卡片按累计行要的宽度,封顶
            id: accMeasure
            visible: false
            text: root.acc + root.pendingText
            font.family: root.pal.family
            font.pixelSize: Math.round(root.fs)
        }
        Text {   // 量"空格"标签和"优选"标签的宽度:多后端时每行都给它们留位置,圆点的列才对得齐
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
        Rectangle {   // 这条线上方读累计行,下方是正在输入的
            x: root.pad + 12
            y: root.pad + root.accVpH + root.accGap / 2 - 0.5
            width: panel.width - (root.pad + 12) * 2
            height: 1
            color: Qt.alpha(root.pal.mute, 0.3)
            visible: root.acc.length > 0 && !root.strip
        }

        // 预编辑字母:每个新字母从下方升入,先染强调色再落回文字色
        Item {
            x: root.pad + 12
            y: root.pad + root.accBlock
            height: root.preH
            visible: !root.strip && root.cardSegs.length === 0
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
            Rectangle {   // 光标:呼吸闪烁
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

        // 分段条:每一段一个小块,光标所在的高亮。已有结果的段显示选中的文字,还在等结果的显示拼音(淡一点、斜体)。
        // 点一块把光标移到那一段,候选行换成它的。放不下时横向滚动,光标所在的段始终可见。
        Item {
            id: segStrip
            x: root.pad + 12
            y: root.pad + root.accBlock
            height: root.preH
            width: Math.max(0, panel.width - (root.pad + 12) * 2)
            visible: !root.strip && root.cardSegs.length > 0
            clip: true
            function reveal() {
                var fl = 0, fr = 0
                for (var i = 0; i < segRep.count; ++i) {
                    const it = segRep.itemAt(i)
                    if (it && it.isFocus) { fl = it.x; fr = it.x + it.width }
                }
                var off = -segRow.x
                if (fr - off > width) off = fr - width
                if (fl - off < 0) off = fl
                segRow.x = -Math.max(0, Math.min(off, Math.max(0, segRow.width - width)))
            }
            onWidthChanged: Qt.callLater(reveal)
            Connections { target: root; function onCardSegsChanged() { Qt.callLater(segStrip.reveal) } }
            Row {
                id: segRow
                height: parent.height
                spacing: 4
                Repeater {
                    id: segRep
                    model: segModel
                    delegate: Rectangle {
                        id: chip
                        required property string text
                        required property bool resolved
                        required property bool focused
                        required property int index
                        readonly property bool isFocus: focused
                        readonly property bool ready: resolved
                        anchors.verticalCenter: parent.verticalCenter
                        height: parent.height - 6
                        width: chipText.implicitWidth + 18
                        radius: 8
                        color: isFocus ? Qt.alpha(root.pal.accent, 0.26)
                             : (chipMouse.containsMouse ? Qt.alpha(root.pal.mute, 0.26) : Qt.alpha(root.pal.mute, 0.12))
                        border.width: isFocus ? 1.5 : 0
                        border.color: root.pal.accent
                        Behavior on color { ColorAnimation { duration: root.dur(100) } }
                        Text {
                            id: chipText
                            anchors.centerIn: parent
                            text: chip.text
                            font.family: root.pal.family
                            font.pixelSize: Math.round(root.fs * 0.8)
                            font.italic: !chip.ready
                            font.letterSpacing: chip.ready ? 0 : 0.4
                            color: chip.ready ? root.pal.text : root.pal.mute
                        }
                        MouseArea {
                            id: chipMouse
                            anchors.fill: parent
                            hoverEnabled: true
                            cursorShape: Qt.PointingHandCursor
                            onClicked: ui.segmentPick(chip.index)
                        }
                    }
                }
            }
        }

        // 高亮方块:一块在行间移动,所以移动有动画,下面的行不动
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

        // 候选行:五个常驻的行,变了的候选原地换
        Repeater {
            model: root.maxRows
            delegate: Item {
                id: row
                required property int index
                readonly property bool active: index < root.cands.length
                readonly property string label: active ? root.cands[index] : ""
                readonly property bool hl: index === root.hlRow
                readonly property bool picked: root.pickIdx === index
                // 多后端:右侧依次是"优选"标签(只有第一页的第一项)、圆点矩阵、"空格"标签的位置(每行都留,矩阵的列才对齐)
                readonly property bool multi: root.hasSrc
                // 候选文字很长时,尾部的控件按"优选标签 → 圆点矩阵 → 空格标签"的顺序依次让位,把宽度还给文字。
                // 判断用卡片的最大行宽(定值),不用此刻的卡片宽度:卡片宽度在动画中,拿它判断会让控件随动画闪。
                readonly property real availW: root.cardMaxW - root.pad * 2
                readonly property real natW: Math.ceil(nat.advanceWidth)                          // 文字排成一行的宽度
                readonly property real coreW: 12 + 24 + 10 + natW + 14                              // 数字徽标、文字和两侧留白
                readonly property bool wrapped: coreW > availW                                      // 控件全收了一行还是放不下:换行
                readonly property real wrapW: availW - 12 - 24 - 10 - 14                            // 换行时文字的宽度(定值,不随卡片宽度动画重排)
                readonly property real txtW: wrapped ? wrapW : Math.max(0, (matrixShown ? matrixX - 6 - (prefShown ? root.prefW + 8 : 0) : width - 14 - capReserve) - 46)
                readonly property int lines: root.rowAlloc[index]
                readonly property real capFullW: multi ? 12 + root.spaceCapW : (hl ? 12 + spaceCap.width : 0)
                readonly property real matFullW: multi ? root.matrixW + 4 + 6 : 0
                readonly property bool capShown: capFullW > 0 && coreW + capFullW <= availW        // 文字再长,"空格"提示也让出来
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
                opacity: root.pickIdx >= 0 && !picked ? 0.22 : (root.dimStaleCands ? 0.45 : 1)
                Behavior on opacity { NumberAnimation { duration: root.dur(120); easing.type: Easing.OutCubic } }

                onWantChanged: root.setWidth(index, active ? want : 0)
                onActiveChanged: { root.setWidth(index, active ? want : 0); root.setRowH(index, active ? height : 0); root.setNatLines(index, active ? Math.max(1, meas.lineCount) : 1) }
                onHeightChanged: root.setRowH(index, active ? height : 0)
                TextMetrics { id: nat; font: txt.font; text: row.label }
                Text {   // 只用来量:同样的字、同样的宽,不限行数,看要排几行(不可见但照常排版)
                    id: meas
                    opacity: 0
                    enabled: false
                    width: row.wrapped ? row.wrapW : 100000      // 没换行的行一行就够,不跟着卡片宽度的动画量
                    text: row.label
                    wrapMode: Text.WrapAtWordBoundaryOrAnywhere
                    font: txt.font
                    onLineCountChanged: root.setNatLines(row.index, row.active ? Math.max(1, lineCount) : 1)
                }
                // 只有原本是空的行(新一轮,或列表变长)播错开的入场;只是候选变了的行原地换,不淡出也不位移:
                // 每次按键整张列表的文字都会换,任何淡入淡出叠在一起就是一次闪。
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

                    MouseArea {   // 流式分段输入:点一行选它(同步组合的卡片点击穿透,收不到)
                        anchors.fill: parent
                        enabled: root.segMode && row.active && !root.candsStale
                        cursorShape: Qt.PointingHandCursor
                        onClicked: ui.candidatePick(row.index)
                    }

                    Rectangle {   // 选中的行变实心
                        anchors.fill: parent
                        radius: 11
                        visible: row.picked
                        color: root.pal.accent
                    }
                    Rectangle {   // 数字徽标:高亮行是实心强调色,其他行只有数字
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
                    Text {
                        id: txt
                        x: 12 + 24 + 10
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
                    Rectangle {   // 优选:第一项为什么是它。主引擎的第一项是中性标签;多数引擎一致推翻了主引擎的第一项时用强调色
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
                    Item {   // 圆点矩阵:每个配置的引擎一列。实心 = 它给出了这个候选;空心 = 它参与了但没有给出;短横 = 这一段里已退出
                        id: matrix
                        visible: row.matrixShown
                        x: row.matrixX
                        width: root.matrixW; height: root.rowH
                        Rectangle {   // 所有参与的引擎都给出了这个候选:一圈淡淡的强调色托底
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
                    Rectangle {   // 空格会确认高亮的候选:在那一行上说明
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

        // 引擎条(多后端):每路一个芯片,顺序和圆点矩阵的列一致。高亮的候选由谁给出,谁的芯片就亮;
        // 参与了但没给出它的变暗;这一段里已退出的画成虚线、标"退出"。引擎中途退出时,它的芯片抖一下。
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
                    property real shake: 0          // 退出时 1 降到 0
                    property real pop: 1            // 重新加入时从 1.25 落回 1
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
                    Rectangle {   // 亮的芯片带一层这个引擎颜色的托底;退出的是虚线框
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
                        opacity: !chip.lane.on || chip.lit ? 1 : 0.55     // 只淡化圆点;文字保持对比度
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
        // 页码,只有多页时显示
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

    // ================= 语音胶囊 =================
    Rectangle {
        id: capsule
        visible: root.voiceShown && !root.multiShown
        width: root.capW
        height: root.capH
        radius: Math.min(height / 2, root.big ? 28 : 26)
        color: root.ink
        // 上中:窗口里贴着上沿(阴影边之下),向下生长;中:居中;下中:贴着下沿,向上生长。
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

        Behavior on width { enabled: root.voiceShown && !root.calm; SpringAnimation { spring: 4.2; damping: 0.36; epsilon: 0.4 } }
        Behavior on height { enabled: root.voiceShown && !root.calm; NumberAnimation { duration: root.dur(260); easing.type: Easing.OutCubic } }

        // 录音圆点:两圈光环向外扩散;识别时变淡呼吸;成功时被对勾取代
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
                color: root.recording ? root.live : root.vPhase === "fail" ? root.vmute : root.paper
                opacity: root.finished ? 0 : (root.working || root.verifying ? 0.55 + 0.25 * Math.sin(root.t * (root.verifying ? 7 : 3.2)) : 1)
                scale: root.finished ? 0.2 : (root.recording ? 1 + 0.12 * Math.max(root.energy, ui.voiceLevel) : 1)
                Behavior on color { ColorAnimation { duration: root.dur(200) } }
                Behavior on scale { NumberAnimation { duration: root.dur(220); easing.type: Easing.OutBack } }
            }
            // 完成:描边画出的对勾,加一圈离开圆点的环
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

        // 条形:录音时随音量(和识别文字的更新)跳动,识别时一束光从左到右扫过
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

        // 状态文字,或说话时的实时文字(最新的字留在视野里)
        Text {
            id: label
            x: 20 + 20 + 12 + (root.barsW + 14) * root.barsShown
            width: root.labelW + 2
            y: (root.headH - height) / 2
            text: root.verifying && root.showText && !root.big ? root.verifyHtml : root.labelText
            // 小胶囊要从左省略,所以用样式文本:它能染色但画不出删除线(富文本能画删除线却不能省略)。
            // 台阶的小胶囊也是这条路;被替换的草稿字在这里只有琥珀色,卡片(medium、large)里有删除线。
            textFormat: root.verifying && root.showText && !root.big ? Text.StyledText : Text.PlainText
            elide: Text.ElideLeft
            maximumLineCount: 1
            color: root.finished ? root.good : (root.showText ? root.paper : root.vmute)
            font.family: root.pal.family
            font.pixelSize: 15
            font.weight: root.showText && !root.big ? Font.Normal : Font.Medium
            font.letterSpacing: root.showText && !root.big ? 0 : 0.6
            Behavior on color { ColorAnimation { duration: root.dur(180) } }
        }

        // 大档位:文字展开成卡片,最多 maxLines 行,更早的行向上滚出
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

        // 校验:一束柔光扫过草稿,然后改动落下(减弱动效时不画)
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
                opacity: Math.min(1, root.sweepP / 0.2) * Math.min(1, (1 - root.sweepP) / 0.3)   // 两端都不出现硬边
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

    // ================= 多引擎:每个引擎一条通道,或结果不一致时的选择卡 =================
    // 版式、尺寸、配色、动效照台阶 taijie-voice-hud 的双引擎卡片(HUD 的 dualCol、RECORD_STRIP、CHOICE_QML)移植。
    // 数据来自 ui.voiceLanes(通道,JSON 数组)、ui.voiceChoice(选择卡,JSON 对象)、ui.voiceRecord(选中率条,JSON 数组),
    // 由 Rust 一侧从 Scene 算出(view.rs)。单引擎时三者都是空的:这一段不出现,胶囊照旧。选择卡取代通道视图。
    function parseList(s) { if (s === "") return []; try { return JSON.parse(s) } catch (e) { return [] } }
    readonly property var laneList: parseList(ui.voiceLanes)
    readonly property var recordList: parseList(ui.voiceRecord)
    readonly property var choiceData: {
        if (ui.voiceChoice === "") return null
        try { return JSON.parse(ui.voiceChoice) } catch (e) { return null }
    }
    readonly property bool choiceOn: choiceData !== null
    readonly property var litIds: (choiceOn && choiceData.rows.length > 0) ? choiceData.rows[clampHl(choiceData.highlight)].ids : []
    readonly property bool laneOn: !choiceOn && laneList.length >= 2
    // 识别还在进行时,对比面板里有一路已经有文字:这一路能点,点了立即选用它此刻的文字(前端转成 SpeechChoose PICK_LANE)。
    // 这时窗口要接收鼠标,否则点击会穿到下面的应用,应用重置输入框,整句语音被取消。没有文字的通道点不了,所以全都没有文字时仍然穿透。
    function laneCanPick(l) { return l.state !== "failed" && l.state !== "no_speech" && cellsText(laneMarks(l.marks)).length > 0 }
    readonly property bool lanePickable: {
        if (!laneOn) return false
        for (var i = 0; i < laneList.length; ++i) if (laneCanPick(laneList[i])) return true
        return false
    }
    readonly property bool multiWanted: ui.voiceVisible && (choiceOn || laneOn)
    property bool multiShown: false             // 面板还在屏幕上(含离场动画)
    property real mAppear: 0                    // 入场弹簧 / 离场淡出
    property real mEnergy: 0                    // 通道的文字一动就踢到 1,再衰减:驱动标题行的条形
    property real emph: 1                       // 选择卡上改动的字亮到几成(卡片出来后才亮起)
    // 多数一致时选择卡折叠成一行(决策 0027):用户一动方向键、或点了票数条,就展开成各项;展开后不再折回去。
    property bool engaged: false
    readonly property bool compact: choiceOn && choiceData.majority === true && !engaged && choiceData.highlight === choiceData.autoIndex
    readonly property real compactBarH: compact ? 26 : 0
    property bool focusDiffs: true              // 选择卡:先看改动周围(折叠),还是全文
    property var rowOverrides: ({})             // 每一行自己的覆盖
    property real cdLeft: 0                     // 倒计时剩余毫秒(界面自己的时钟)
    property real cdAt: 0                       // 收到这个选择 Scene 的本地时刻(Date.now)
    readonly property bool counting: multiShown && choiceOn && choiceData.cdTotal > 0

    // ---- 尺寸(随档位,台阶的数) ----
    readonly property real laneTxtPx: [16, 22, 28][sizeIdx]
    readonly property real laneNamePx: [13, 15, 17][sizeIdx]
    readonly property real laneBadgePx: [12, 13, 14][sizeIdx]
    readonly property real laneLeftW: choiceHasMerged ? [96, 112, 128][sizeIdx] : [72, 84, 96][sizeIdx]
    readonly property real laneLeftH: [38, 44, 50][sizeIdx]
    readonly property real recordH: [44, 47, 50][sizeIdx]
    readonly property real recordBlockH: (recordList.length > 0 && !compact) ? recordH + laneGap : 0
    readonly property real laneGap: 8
    readonly property real laneLineH: Math.round(laneTxtPx * 1.4)
    readonly property int laneMaxLines: laneList.length >= 4 ? 2 : [2, 3, 3][sizeIdx]
    readonly property real baseCardW: Math.min([580, 700, 820][sizeIdx], Math.max(Screen.width, 480) - 64)
    readonly property real maxCardW: Math.max(baseCardW, Math.min(Math.round(Screen.width * 0.7), 1800))
    readonly property bool choiceHasMerged: {
        if (!choiceOn) return false
        for (var i = 0; i < choiceData.rows.length; ++i) if (choiceData.rows[i].ids.length > 1) return true
        return false
    }
    // 选择卡按对齐的差异列取宽:每处改动和它周围留下的字并排放,宽度从档位的宽度长到 maxCardW。放不下的行改成换行的全文。
    property bool isLong: false                 // 文字太长,没有对齐的列
    property var slotLevels: []                 // 每一档折叠的列宽(recomputeSlots 量;档位见 diff.rs 的 FOLD_LEVELS,从宽到紧)
    property var cellKinds: []                  // 每行每列:改动的格子在各路里是多数(0)、持平(1)还是个别(2)
    function chromeW(folded) { return 2 * cardPad + 24 + laneLeftW + 12 + (folded ? 48 : 0) }
    // 挑第一个放得下的折叠档:各路始终是一行,改动竖着对齐。都放不下才用第 0 档,那时各行退回换行的全文。
    readonly property int foldLevel: {
        for (var l = 0; l < slotLevels.length; ++l)
            if (slotLevels[l].total <= maxCardW - chromeW(slotLevels[l].folded)) return l
        return 0
    }
    readonly property var slotInfo: slotLevels.length > foldLevel ? slotLevels[foldLevel] : ({ w: [], off: [], total: 0, diff: [], folded: false })
    readonly property bool hasFolded: slotInfo.folded === true   // 有行折叠了没改动的部分
    readonly property bool aligned: choiceOn && choiceData.aligned && slotInfo.w.length > 0
    readonly property real alignedChromeW: 2 * cardPad + 24 + laneLeftW + 12 + (hasFolded ? 48 : 0)
    readonly property real alignedTextW: Math.max(80, multiW - 2 * cardPad - 24 - laneLeftW - 12 - (hasFolded ? 48 : 0))
    readonly property bool alignedFits: aligned && slotInfo.total <= Math.max(alignedTextW, maxCardW - alignedChromeW)
    readonly property real multiW: choiceOn
        ? (alignedFits ? Math.min(maxCardW, Math.max(baseCardW, Math.ceil(alignedChromeW + slotInfo.total))) : (isLong ? maxCardW : baseCardW))
        : baseCardW
    readonly property real maxBodyH: Math.max(220, Math.min(Screen.height - 2 * vpad - 24, Math.round(Screen.height * 0.78)) - headH - 48 - recordBlockH)
    readonly property real perRowMaxH: choiceOn ? Math.max(56, Math.floor((maxBodyH - (choiceData.rows.length - 1) * laneGap) / choiceData.rows.length)) : 56
    // 阅读条:折叠的差异列只剩碎片,当前高亮的那一路整句写在各行下面(那一行自己展开成全文时不重复)
    readonly property int pickRow: choiceOn ? clampHl(choiceData.highlight) : 0
    readonly property bool readOn: choiceOn && !compact && alignedFits && hasFolded && !isRowFull(pickRow)
    readonly property real readBlockH: readOn ? readStrip.height + laneGap : 0
    readonly property real multiBoxH: choiceOn
        ? headH + recordBlockH + choiceCol.implicitHeight + readBlockH + compactBarH + 8 + 40 + 8
        : headH + recordBlockH + liveCol.implicitHeight + 18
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
    readonly property string countdownText: counting ? Math.ceil(cdLeft / 1000) + (compact ? " 秒后自动确认" : " 秒后自动选用" + choiceData.auto) : ""

    function countState(s) { var n = 0; for (var i = 0; i < laneList.length; ++i) if (laneList[i].state === s) ++n; return n }
    function laneBadge(s) {
        return s === "listen" ? "聆听" : s === "recognizing" ? "识别" : s === "ready" ? "就绪"
             : s === "no_speech" ? "没听清" : s === "failed" ? "不可用" : s
    }
    // 琥珀留给"这几路读得不同",所以还在工作的通道用纸色
    function laneBadgeColor(s) { return s === "ready" ? good : s === "listen" ? live : (s === "failed" || s === "no_speech") ? vmute : paper }
    function laneHint(s) { return s === "no_speech" ? "没听清" : s === "failed" ? "这一路暂不可用" : "…" }
    function surfaceTint(c, a) { return Qt.rgba(ink.r + (c.r - ink.r) * a, ink.g + (c.g - ink.g) * a, ink.b + (c.b - ink.b) * a, 1) }
    // 向纸色退后一步,让眼睛落在改动上(台阶的 dimmed)
    function dimmed(f) { return Qt.rgba(paper.r + (ink.r - paper.r) * 0.4 * f, paper.g + (ink.g - paper.g) * 0.4 * f, paper.b + (ink.b - paper.b) * 0.4 * f, 1) }
    function cellsText(cells) { var o = ""; for (var i = 0; i < cells.length; ++i) o += cells[i][1]; return o }
    function cellsHaveDiff(cells) { for (var i = 0; i < cells.length; ++i) if (cells[i][0] === "d") return true; return false }
    // 一段文字的标注:marks 是 [[文字, "s"|"d"], ...];改动的字琥珀色加下划线。dim 为 0 到 1:没改动的字退后几成。
    // 选择卡再传 kinds(每个格子是多数 0、持平 1、个别 2):多数的改动字淡一档不划线,个别的最亮,
    // bg 为真时改动的字还垫一层底色(换行的全文里没有格子的底,靠它一眼找到)。
    function diffSpan(body, e, kind, bg) {
        var css = "color:" + tint(warn, e * (kind === 0 ? 0.6 : (kind === 1 ? 0.88 : 1))) + ";font-weight:" + (kind === 0 ? 500 : 600)
        if (kind !== 0) css += ";text-decoration:underline"
        if (bg && kind !== 0) css += ";background-color:" + surfaceTint(warn, e * (kind === 1 ? 0.2 : 0.3))
        return '<span style="' + css + '">' + body + '</span>'
    }
    function marksToHtml(marks, e, dim, forceDim, kinds, bg) {
        var out = ""
        var back = dim > 0 && (forceDim || cellsHaveDiff(marks))
        for (var i = 0; i < marks.length; ++i) {
            var m = marks[i]
            if (m[0] === "d") out += diffSpan(m[1].length ? esc(m[1]) : "&#8194;", e, (kinds && kinds[i] !== undefined) ? kinds[i] : 2, bg === true)
            else if (back) out += '<span style="color:' + dimmed(dim) + '">' + esc(m[1]) + '</span>'
            else out += esc(m[1])
        }
        return out
    }
    // 通道的标注是 [文字, "s"|"d"],选择卡的格子是 ["s"|"d", 文字]:统一成后者
    function laneMarks(segs) { var o = []; for (var i = 0; i < segs.length; ++i) o.push([segs[i][1], segs[i][0]]); return o }
    // 合并的项把几个引擎的颜色按列铺开:每个引擎占一列,列与列之间平滑过渡(台阶的 columnPos 和 columnColor)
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
        var shown = names.length > 3 ? 2 : names.length     // 十个引擎说同一句时,名字列放不下:前两个加"等 N 路"
        for (var i = 0; i < shown; ++i)
            parts.push('<span style="color:' + (colors[i] || "#9aa0a8") + '">' + esc(names[i]) + '</span>')
        var out = parts.join('<span style="color:' + vmute + '"> + </span>')
        if (shown < names.length) out += '<br><span style="color:' + vmute + '">共 ' + names.length + ' 路</span>'
        return out
    }
    function isRowFull(i) { var ov = rowOverrides[i]; return ov === undefined ? !focusDiffs : !!ov }
    function toggleRowFull(i) { var f = Object.assign({}, rowOverrides); f[i] = !isRowFull(i); rowOverrides = f }
    function resetFull() { focusDiffs = true; rowOverrides = ({}); engaged = false }
    // 用户动了高亮(不在 Gateway 默认选的那一项上):说明他想看别的,选择卡展开
    function noteEngaged() { if (choiceOn && choiceData.highlight !== choiceData.autoIndex) engaged = true }
    TextMetrics { id: slotTm; font.family: root.pal.family; font.pixelSize: root.laneTxtPx }
    function foldOf(row) { var f = row.folds; return (f && f.length > foldLevel) ? f[foldLevel] : row.fold }
    function rowKinds(r) { return cellKinds[r] || [] }
    function kindAt(r, c) { var k = cellKinds[r]; return (k && k[c] !== undefined) ? k[c] : 2 }
    function normCell(t) { return t.toLowerCase().replace(/[\s,.;:!?，。、；：！？]/g, "") }
    // 某一档折叠:每一列的宽度(取各行里最宽的)、列的起点、总宽;哪些列是改动列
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
    // 每个改动的格子在各路里是多数、持平还是个别:两路时两个都是个别;三路以上,最多人一致的是多数,和它平手的是持平,其余是个别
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
    function recomputeSlots() {
        var d = choiceData
        var longest = 0
        if (d !== null) for (var r = 0; r < d.rows.length; ++r) longest = Math.max(longest, cellsText(d.rows[r].full).length)
        isLong = longest > 48
        if (d === null || !d.aligned || d.rows.length === 0) { slotLevels = []; cellKinds = []; return }
        var nCols = d.rows[0].full.length
        var nLevels = d.rows[0].folds ? d.rows[0].folds.length : 1
        var levels = []
        for (var l = 0; l < nLevels; ++l) levels.push(measureLevel(d, l, nCols))
        slotLevels = levels
        cellKinds = computeKinds(d, nCols)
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
    // 选择卡出来时,字先在原处,改动过 140 毫秒后才亮起
    SequentialAnimation {
        id: emphAnim
        PauseAnimation { duration: 140 }
        NumberAnimation { target: root; property: "emph"; from: 0; to: 1; duration: 380; easing.type: Easing.OutCubic }
    }
    onChoiceOnChanged: {
        if (choiceOn) {
            resetFull()
            emphAnim.stop(); emph = calm ? 1 : 0
            if (!calm) emphAnim.restart()
        } else { emphAnim.stop(); emph = 1 }
    }
    // 有通道或选择卡的 Scene 到了:面板入场(已在屏上就不重播),并按这个 Scene 更新倒计时。
    function applyMulti() {
        mExit.stop()
        if (!multiShown) { multiShown = true; mAppear = 0 }
        if (calm) mAppear = 1
        else if (mAppear < 0.999 && !mEnter.running) mEnter.restart()
        syncChoiceClock()
    }
    // 没有通道也没有选择卡了:取消、没听到、或已经选定。取消和完成立刻收起(完成后语音胶囊接着显示结果)。
    function leaveMulti() {
        if (!multiShown) return
        if (ui.exitImmediate || ui.voicePhase === 3) { closeMulti(); return }
        if (mExit.running) return
        mEnter.stop(); mExit.restart()
    }
    function closeMulti() { mEnter.stop(); mExit.stop(); multiShown = false; mAppear = 0; resetFull(); cdLeft = 0 }

    // 沿着通道边框跑的一段光:只在边上,不进表面,中间的字保持安静的底色(台阶的 EdgeLight)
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

    // 选中率条:标题行和通道之间,每个引擎一格,近 90 天它的文字被你选中的比例(数字和各自的 0 到 100% 的条)和次数。
    // 没有记录的引擎写"无记录",不写 0%。选择卡上,高亮那一行的引擎读得最亮、带选中的绿色,别的退后,
    // 卡上没有文字的引擎变暗:移动高亮就看得出是谁的记录。
    component RecordStrip: Item {
        id: strip
        property var lit: null            // 选择卡:高亮那一行的引擎 id 列表;通道视图为 null
        property bool fillAnim: true      // 条从 0 长到位(只在通道视图)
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

                Text {
                    id: cellName
                    x: 8
                    anchors.top: parent.top
                    anchors.topMargin: 5
                    text: modelData.name
                    color: cell.hue
                    font.family: root.pal.family; font.pixelSize: root.laneBadgePx; font.weight: Font.Medium
                }
                Text {   // 被选中的次数:名字旁边放得下才显示
                    id: cellCount
                    objectName: "recordCount"
                    anchors.right: parent.right
                    anchors.rightMargin: 8
                    anchors.verticalCenter: cellName.verticalCenter
                    visible: cell.has && cellName.implicitWidth + 8 + implicitWidth <= cell.inner
                    text: cell.has ? modelData.won + "次" : ""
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
                    color: Qt.rgba(1, 1, 1, 0.12)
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
        y: root.voicePlace === 3 ? root.vpad + (1 - Math.min(root.mAppear, 1)) * 18
                                 : root.vpad - (root.voicePlace === 2 ? 0 : (1 - Math.min(root.mAppear, 1)) * 18)
        width: root.multiW
        height: root.multiBoxH
        radius: Math.min(height / 2, root.sizeIdx > 0 ? 28 : 26)
        color: root.ink
        opacity: Math.min(1, root.mAppear * 1.8)
        scale: 0.7 + 0.3 * Math.min(root.mAppear, 1.04)
        transformOrigin: root.voicePlace === 2 ? Item.Center : (root.voicePlace === 3 ? Item.Bottom : Item.Top)
        Accessible.role: Accessible.StaticText
        Accessible.name: root.choiceOn ? "选择更合适的语音结果，" + root.diffLabel : "语音输入：" + root.laneStatusText

        // ---------- 标题行:通道视图 ----------
        // 录音圆点:两圈光环向外扩散;识别时变淡呼吸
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
        }
        // 条形:聆听时随文字更新和音量跳动,识别时一束光从左到右扫过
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
            text: root.laneStatusText
            color: root.vmute
            font.family: root.pal.family; font.pixelSize: 15; font.weight: Font.Medium; font.letterSpacing: 0.6
        }
        Text {   // 有的通道已就绪、别的还在工作:进度
            visible: root.laneOn && root.readyLanes > 0 && root.readyLanes < root.laneList.length
            x: multi.width - 24 - width
            y: (root.headH - height) / 2
            text: root.readyLanes + "/" + root.laneList.length + " 已就绪"
            color: root.vmute
            font.family: root.pal.family; font.pixelSize: 12
        }

        // ---------- 标题行:选择卡 ----------
        Rectangle {   // 圆点还在聆听的位置,现在在等一个回答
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
            visible: root.counting && root.cdLeft > 0
            x: hdrTitle.x + hdrTitle.width + 14
            y: (root.headH - height) / 2
            text: root.countdownText
            color: root.warn
            font.family: root.pal.family; font.pixelSize: 12; font.weight: Font.Medium
        }
        Rectangle {   // 剩余时间:标题行下面一条细条,向右缩短
            objectName: "choiceAutoBar"
            x: root.cardPad
            y: root.headH - 3
            height: 2; radius: 1
            visible: root.counting && root.cdLeft > 0
            width: root.counting ? (multi.width - 2 * root.cardPad) * root.clamp(root.cdLeft / Math.max(1, root.choiceData.cdTotal), 0, 1) : 0
            color: root.warn
            opacity: 0.85
        }
        Row {
            visible: root.choiceOn
            anchors.right: parent.right
            anchors.rightMargin: root.cardPad
            y: (root.headH - height) / 2
            spacing: 10
            Rectangle {   // 行里显示哪种文字:两态开关,两个态都写出来,当前的亮着
                objectName: "choiceFocusToggle"
                visible: root.hasFolded && !root.compact
                width: segFocus.implicitWidth + segFull.implicitWidth + 2 * 14 + 6
                height: 24
                radius: 8
                color: Qt.rgba(1, 1, 1, focusToggleMa.containsMouse ? 0.09 : 0.05)
                border.width: 1
                border.color: Qt.rgba(1, 1, 1, 0.1)
                anchors.verticalCenter: parent.verticalCenter
                Behavior on color { ColorAnimation { duration: root.dur(120) } }
                Accessible.role: Accessible.Button
                Accessible.name: root.focusDiffs ? "当前为差异聚焦，点击展开完整全文" : "当前为完整全文，点击切换差异聚焦"
                Rectangle {   // 亮着的那一半
                    x: 3 + (root.focusDiffs ? 0 : segFocus.implicitWidth + 14)
                    y: 3
                    width: (root.focusDiffs ? segFocus.implicitWidth : segFull.implicitWidth) + 14
                    height: parent.height - 6
                    radius: 6
                    color: root.focusDiffs ? Qt.rgba(root.warn.r, root.warn.g, root.warn.b, 0.2) : Qt.rgba(1, 1, 1, 0.16)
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

        // ---------- 选中率条(通道视图和选择卡各有一条,位置相同) ----------
        RecordStrip {
            id: mRecord
            x: root.cardPad
            y: root.headH
            width: multi.width - 2 * root.cardPad
            lit: root.choiceOn ? root.litIds : null
            fillAnim: !root.choiceOn
        }

        // ---------- 通道视图:每个引擎一条横向的行 ----------
        Column {
            id: liveCol
            visible: root.laneOn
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
                    readonly property color laneColor: Qt.color(modelData.color)
                    readonly property bool ready: st === "ready"
                    readonly property bool dormant: st === "failed" || st === "no_speech"
                    readonly property string plain: root.cellsText(marks)
                    readonly property real textW: width - 2 * 12 - root.laneLeftW - 12
                    // 富文本的高度比行数乘行高多一点点(几个像素):按行数算,免得总比视口高一截、顶上白白多一道渐隐
                    readonly property real textH: Math.max(1, Math.min(root.laneMaxLines, Math.round(ltxt.contentHeight / root.laneLineH))) * root.laneLineH
                    readonly property real tintAlpha: ready ? 0.17 : (dormant ? 0.045 : 0.13)
                    readonly property color surfaceTone: root.surfaceTint(laneColor, tintAlpha)
                    // 颜色只在边框上活着:引擎在听时一段光沿着边跑(识别时更快),每来一个字胀一下,就绪时跑一遍然后歇着。
                    property real en: 0               // 这条通道的文字一动就踢到 1,再衰减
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
                                        : (dormant ? Qt.rgba(1, 1, 1, 0.08) : Qt.rgba(laneColor.r, laneColor.g, laneColor.b, Math.min(0.5, 0.26 + 0.2 * en)))
                    Behavior on color { ColorAnimation { duration: root.dur(220) } }
                    Behavior on border.color { ColorAnimation { duration: root.dur(120) } }
                    Behavior on height { enabled: root.multiShown && !root.calm; NumberAnimation { duration: root.dur(200); easing.type: Easing.OutCubic } }
                    EdgeLight {
                        anchors.fill: parent
                        radius: parent.radius
                        hue: Qt.lighter(lane.laneColor, 1.25)
                        pos: lane.sweep
                        halfW: 0.24 + 0.16 * lane.en
                        peak: root.calm || lane.dormant ? 0 : (lane.st === "listen" ? 0.7 + 0.3 * lane.en : (lane.st === "recognizing" ? 0.9 : (lane.settle < 1 ? 0.9 : 0)))
                    }
                    readonly property bool pickable: !dormant && plain.length > 0
                    Accessible.role: pickable ? Accessible.Button : Accessible.StaticText
                    Accessible.name: modelData.name + root.laneBadge(st) + (plain.length ? "：" + plain : "")
                    Accessible.onPressAction: if (pickable) ui.lanePick(index)

                    // 整行可点:点击即选用这一路此刻的文字(识别还在进行时;前端转成 SpeechChoose PICK_LANE)。没有文字的通道点不了。
                    Rectangle {
                        anchors.fill: parent
                        radius: parent.radius
                        color: Qt.rgba(1, 1, 1, 0.07)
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
                                Canvas {   // 就绪:描边画出的对勾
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

                    // 通道的文字:最新的几行留在视野里,更早的行滚出去时顶上有一道柔和的渐隐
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
                            text: lane.plain.length ? root.marksToHtml(lane.marks, 0.8, 0, false) : '<span style="color:' + root.vmute + '">' + root.esc(root.laneHint(lane.st)) + '</span>'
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

        // ---------- 选择卡:每个文字一行 ----------
        Column {
            id: choiceCol
            visible: root.choiceOn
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
                    property real lift: selected ? 1 : 0       // 将要选用的那一行读得最亮
                    Behavior on lift { enabled: root.multiShown && !root.calm; NumberAnimation { duration: root.dur(160); easing.type: Easing.OutCubic } }
                    readonly property string diffBadge: (root.compact || root.choiceData.rows.length < 3) ? "" : (!root.choiceData.aligned ? "差异较大" : (modelData.diffs > 0 ? modelData.diffs + " 处不同" : ""))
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

                    // 合并的项:从左到右的渐变边框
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

                    // 每个改动列后面一道竖轨:同一处改动在各个引擎之间竖着读下来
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
                            color: Qt.rgba(root.warn.r, root.warn.g, root.warn.b, 0.03 * root.emph)
                            border.width: 1
                            border.color: Qt.rgba(root.warn.r, root.warn.g, root.warn.b, 0.10 * root.emph)
                        }
                    }

                    // 左边一列:引擎名(合并的用各自的颜色连起来)、编号、处数或字数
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
                                color: crow.selected ? root.good : Qt.rgba(1, 1, 1, 0.12)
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

                    // 对齐的差异列(这一行没有展开成全文时)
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
                                readonly property real kScale: kind === 2 ? 1 : (kind === 1 ? 0.8 : 0.45)
                                x: index < root.slotInfo.off.length ? root.slotInfo.off[index] : 0
                                width: index < root.slotInfo.w.length ? root.slotInfo.w[index] : 0
                                height: parent.height
                                Rectangle {
                                    visible: isDiff
                                    anchors.verticalCenter: parent.verticalCenter
                                    width: parent.width
                                    height: root.laneLineH + 6
                                    radius: 6
                                    color: Qt.rgba(root.warn.r, root.warn.g, root.warn.b, (0.08 + 0.08 * crow.lift) * root.emph * kScale)
                                    border.width: 1
                                    border.color: Qt.rgba(root.warn.r, root.warn.g, root.warn.b, (0.24 + 0.30 * crow.lift) * root.emph * kScale)
                                }
                                Rectangle {
                                    visible: isPureGap
                                    anchors.centerIn: parent
                                    width: Math.min(14, Math.max(8, parent.width - 8))
                                    height: 2
                                    radius: 1
                                    color: root.tint(root.warn, root.emph * (kind === 0 ? 0.6 : 1))
                                }
                                Text {
                                    visible: !isPureGap
                                    anchors.verticalCenter: parent.verticalCenter
                                    width: parent.width
                                    horizontalAlignment: (isDiff || isFoldMark) ? Text.AlignHCenter : Text.AlignLeft
                                    text: root.marksToHtml([modelData], root.emph, root.emph * (1 - 0.75 * crow.lift), true, [kind], false)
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

                    // 全文(这一行展开了、或放不下对齐的列):可滚动,放不下时上下有渐隐和细滚动条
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
                                text: root.marksToHtml(crow.plainCells, root.emph, root.emph * (1 - 0.75 * crow.lift), false, root.rowKinds(crow.index), true)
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

                    // 整行可点:点击即确认这一项(前端转成 SpeechChoose 确认)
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

                    // 这一行有折叠的部分时:一个小药丸"全文 / 聚焦"
                    Rectangle {
                        visible: crow.hasFoldedText && !root.compact
                        anchors.right: parent.right
                        anchors.verticalCenter: parent.verticalCenter
                        anchors.rightMargin: 10
                        width: cellToggleLbl.implicitWidth + 12
                        height: 18
                        radius: 6
                        color: cellToggleMa.containsMouse ? Qt.rgba(1, 1, 1, 0.16) : Qt.rgba(1, 1, 1, 0.08)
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

        // 阅读条:折叠的差异列只剩碎片,这里把当前高亮的那一路整句写出来,改动照样标出,免得只看碎片丢了语境
        Rectangle {
            id: readStrip
            objectName: "readStrip"
            readonly property var row: root.readOn ? root.choiceData.rows[root.pickRow] : null
            readonly property color tone: row ? Qt.color(row.colors[0] || "#9aa0a8") : "#9aa0a8"
            visible: root.readOn
            x: root.cardPad
            y: root.headH + root.recordBlockH + choiceCol.implicitHeight + root.laneGap
            width: multi.width - 2 * root.cardPad
            // 整句再长也只占最多 readMaxLines 行:富文本不认 maximumLineCount 和 elide,所以靠视口裁切,放不下的在底部渐隐。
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
                    text: readStrip.row ? root.marksToHtml(readStrip.row.full, root.emph, root.emph * 0.3, false, root.rowKinds(root.pickRow), true) : ""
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

        // 多数一致时的票数条:每一项一段,段宽按引擎数;点它展开(键盘是 ↓)。展开后消失
        Item {
            id: voteBar
            objectName: "voteBar"
            visible: root.compact
            x: root.cardPad
            y: root.headH + root.recordBlockH + choiceCol.implicitHeight + 8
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
                        readonly property real share: modelData.ids.length / Math.max(1, root.choiceData.total)
                        width: Math.max(6, (voteRow.width - 3 * (root.choiceData.rows.length - 1)) * share)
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

        // 页脚:按键提示(按键由前端处理,这里只是告诉人怎么按)和"都不使用 Esc"
        Item {
            id: mFoot
            visible: root.choiceOn
            x: root.cardPad
            y: root.headH + root.recordBlockH + choiceCol.implicitHeight + root.readBlockH + root.compactBarH + 8
            width: multi.width - 2 * root.cardPad
            height: 40
            Row {
                anchors.verticalCenter: parent.verticalCenter
                spacing: 16
                Repeater {
                    model: !root.choiceOn ? [] : root.compact
                        ? [ { k: "Enter", t: "确认" }, { k: "↓", t: "看另外 " + (root.choiceData.rows.length - 1) + " 种" } ]
                        : [ { k: root.keyLabel, t: "选择" }, { k: "↑ ↓", t: "切换" }, { k: "Enter", t: "确认" } ]
                    delegate: Row {
                        required property var modelData
                        spacing: 6
                        Rectangle {
                            width: keyLbl.implicitWidth + 12; height: 18; radius: 5
                            color: Qt.rgba(1, 1, 1, 0.1)
                            anchors.verticalCenter: parent.verticalCenter
                            Text { id: keyLbl; anchors.centerIn: parent; text: modelData.k; color: root.paper; font.family: root.pal.family; font.pixelSize: 11; font.weight: Font.Medium }
                        }
                        Text { text: modelData.t; color: root.vmute; font.family: root.pal.family; font.pixelSize: 12; anchors.verticalCenter: parent.verticalCenter }
                    }
                }
            }
            Rectangle {
                anchors.right: parent.right
                anchors.verticalCenter: parent.verticalCenter
                width: cancelRow.implicitWidth + 20
                height: 28
                radius: 8
                color: Qt.rgba(1, 1, 1, 0.05)
                Row {
                    id: cancelRow
                    anchors.centerIn: parent
                    spacing: 8
                    Text { text: "都不使用"; color: root.paper; font.family: root.pal.family; font.pixelSize: 12; anchors.verticalCenter: parent.verticalCenter }
                    Rectangle {
                        width: escLbl.implicitWidth + 10; height: 16; radius: 4
                        color: Qt.rgba(1, 1, 1, 0.1)
                        anchors.verticalCenter: parent.verticalCenter
                        Text { id: escLbl; anchors.centerIn: parent; text: "Esc"; color: root.vmute; font.family: root.pal.family; font.pixelSize: 10; font.weight: Font.Medium }
                    }
                }
            }
        }

        // 一个选择框滑过各行:高亮换行时平滑地移过去
        Rectangle {
            id: sel
            property var target: null
            function retarget() { target = (root.choiceOn && choiceRep.count > 0) ? choiceRep.itemAt(root.clampHl(root.choiceData.highlight)) : null }
            visible: target !== null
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

    // ================= 能力状态提示 =================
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
