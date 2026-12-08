import QtQuick
import pinshuo.ui

// 候选卡片、语音胶囊和状态提示。内容全部来自 UiBridge 的属性(Rust 一侧由界面协议的 Scene 算出)。
//
// 视觉和动效取自台阶输入法(taijie-candidates、taijie-voice-hud),对照清单见 docs/ui-parity-taijie.md:
//   - 配色、字体、动画速度跟随系统(ui.theme,Rust 一侧 theme.rs 从 kdeglobals 和 fcitx5 的 classicui.conf 算出);
//   - 候选卡片:弹簧入场、行逐个错开出现、数字徽标和"空格"标签、预编辑字母逐个升入、累计行里待确认的词加下划线、高亮方块弹簧移动;
//   - 语音:深色胶囊(圆点、两圈光环、7 根条随音量跳动)、入场弹簧、完成时绿色对勾和扩散环、没听清时抖动;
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
    readonly property real cardMaxH: pad * 2 + accMaxLines * accLineH + accGap + preH + gap + maxRows * rowH + (maxRows - 1) * rowGap + footH

    // ---- 候选卡片的状态 ----
    property bool cardShown: false              // 卡片还在屏幕上(含离场前的停留)
    property var cands: []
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

    readonly property int hlRow: Math.min(Math.max(0, hlIdx), Math.max(0, cands.length - 1))
    readonly property real rowsH: cands.length > 0 ? cands.length * rowH + (cands.length - 1) * rowGap : 0
    // 待确认的词:高亮候选,空格会把它接到累计行后面。累计行里有字之后才显示(第一个词有自己的行)。
    readonly property string pendingText: (acc.length > 0 && !strip && pickIdx < 0 && cands.length > 0) ? cands[hlRow] : ""
    readonly property real accVpH: acc.length > 0 ? accLineH * Math.min(Math.max(accText.lineCount, 1), accMaxLines) : 0
    property real accBlock: acc.length > 0 ? accVpH + (strip ? 0 : accGap) : 0
    Behavior on accBlock { enabled: root.cardShown && !root.calm; NumberAnimation { duration: root.dur(190); easing.type: Easing.OutExpo } }
    readonly property real preBlock: strip ? 0 : preH + (cands.length > 0 ? gap + rowsH : 0)
    readonly property real footTop: pad + accBlock + preBlock
    readonly property real preW: preRow.width + 30
    readonly property real accW: acc.length > 0 ? accMeasure.implicitWidth + 24 : 0
    readonly property real panelW: Math.min(cardMaxW, Math.max(240, Math.max(maxRowW, preW, accW) + pad * 2))
    readonly property real panelH: footTop + pad + (pageTotal > 1 && !strip ? footH : 0)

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
        if (!cardShown) {
            preModel.clear(); cands = []
            entering = true; enterEnd.restart()
            appear = 0; cardShown = true
        }
        syncPreedit(ui.preedit)
        cands = ui.candidates === "" ? [] : ui.candidates.split("\u001f")
        hlIdx = ui.highlight; pageNo = ui.pageIndex + 1; pageTotal = Math.max(1, ui.pageCount)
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
        if (calm) { enterAnim.stop(); appear = 1 }
        else if (appear < 0.999) enterAnim.restart()   // 已经落定:打字不重播入场
    }
    // 一个没有卡片的 Scene:按离场方式离开。
    function cardGone() {
        if (!cardShown) return
        if (ui.exitImmediate) { closeNow(); return }
        if (exitAnim.running) return
        if (lingerTimer.running) return
        leaveConfirmed = acc.length > 0
        if (acc.length > 0) { cands = []; hlIdx = 0; pageNo = 1; pageTotal = 1; pickIdx = -1; preModel.clear(); strip = true; lingerTimer.interval = 1500 }
        else lingerTimer.interval = 360
        lingerTimer.restart()
    }
    function exitNow(confirmed) {
        if (!cardShown) return
        enterAnim.stop()
        exitLift.to = confirmed ? -10 : 6
        exitAnim.duration = dur(confirmed ? 220 : 160)
        exitAnim.restart()
    }
    function closeNow() {
        lingerTimer.stop(); enterAnim.stop(); exitAnim.stop()
        acc = ""; lastCommit = ""; strip = false; freshAnim.stop(); fresh = 0
        cands = []; pickIdx = -1; lift = 0; appear = 0; preModel.clear()
        cardShown = false
    }

    Timer { id: enterEnd; interval: 520; onTriggered: root.entering = false }
    Timer { id: lingerTimer; onTriggered: root.exitNow(root.leaveConfirmed) }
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
    // 覆盖层模式(0 普通窗口,1 layer-shell,2 X11):不抢焦点、点击穿透。选择卡出现时例外:窗口接收鼠标,可以点选一项。
    // X11 上再绕过窗口管理器,否则它会给窗口加边框、焦点和位置策略。layer-shell 的层和键盘交互在 C++ 薄壳里设。
    flags: Qt.FramelessWindowHint | Qt.WindowStaysOnTopHint | Qt.WindowDoesNotAcceptFocus
           | (ui.overlayMode !== 0 && !(root.multiShown && root.choiceOn) ? Qt.WindowTransparentForInput : 0)
           | (ui.overlayMode === 2 ? Qt.X11BypassWindowManagerHint : (ui.overlayMode === 0 ? Qt.Tool : 0))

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
        const cw = panelW
        const ch = panelH
        let px, py, s
        if (ui.caretKnown) {
            s = screenNamed(ui.outputName) || screenAt(ui.caretX, ui.caretY) || screens[0]
            px = ui.caretX
            py = ui.caretY + ui.caretH + 6
            if (py + ch > s.virtualY + s.height - edge) py = ui.caretY - 6 - ch
        } else if (ui.popupKnown) {
            // KWin 把系统候选窗放在光标下方;下方放不下时放在上方。卡片比候选窗高(累计行、页脚),
            // 所以先试 KWin 选的那一侧,放不下再试另一侧(光标高度没有报告,按 24 估计),最后夹进屏幕。
            s = screenNamed(ui.popupOutput) || screenAt(ui.popupX, ui.popupY) || screens[0]
            const popupBottom = ui.popupY + ui.popupH
            const flipped = popupBottom > s.virtualY + s.height - 56
            const estCaretH = 24
            const below = flipped ? popupBottom + estCaretH + 6 : ui.popupY + 6
            const above = flipped ? popupBottom - ch - 6 : ui.popupY - estCaretH - ch - 6
            const fits = function (y) { return y >= s.virtualY + edge && y + ch <= s.virtualY + s.height - edge }
            const first = flipped ? above : below
            const second = flipped ? below : above
            px = ui.popupX
            py = fits(first) ? first : (fits(second) ? second : first)
        } else {
            s = screenNamed(ui.outputName) || screens[0]
            px = s.virtualX + (s.width - cw) / 2
            py = s.virtualY + s.height * 0.75 - ch / 2
        }
        // 内容左缘在光标左缘左 6 像素(只在有光标或候选窗位置时),夹进屏幕。
        if (ui.caretKnown || ui.popupKnown) px -= 6
        px = clamp(px, s.virtualX + edge, s.virtualX + s.width - cw - edge)
        py = clamp(py, s.virtualY + edge, s.virtualY + s.height - ch - edge)
        return Qt.point(Math.round(px) - shadowPad, Math.round(py) - shadowPad)
    }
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
        anchors.fill: parent
        z: -1
        Repeater {
            model: 5
            Rectangle {
                anchors.fill: parent
                anchors.margins: -(index + 1) * 2
                anchors.topMargin: -(index + 1) * 2 + 3
                radius: parent.radiusOf + (index + 1) * 2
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
        y: root.shadowPad + (1 - root.appear) * 14 + root.lift
        width: root.panelW
        height: root.panelH
        radius: 16
        color: root.pal.surface
        border.color: Qt.alpha(root.pal.mute, 0.28)
        opacity: Math.min(1, root.appear * 2.2)
        scale: 0.95 + 0.05 * Math.min(root.appear, 1.04)
        transformOrigin: Item.Top
        Accessible.role: Accessible.List
        Accessible.name: "拼说候选"
        Accessible.description: root.acc

        Behavior on width { enabled: root.cardShown && !root.calm && !root.entering; SpringAnimation { spring: 4.4; damping: 0.4; epsilon: 0.4 } }
        Behavior on height { enabled: root.cardShown && !root.calm && !root.entering; NumberAnimation { duration: root.dur(190); easing.type: Easing.OutExpo } }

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

        // 高亮方块:一块在行间移动,所以移动有动画,下面的行不动
        Rectangle {
            id: hlBox
            objectName: "hlBox"
            x: root.pad
            y: root.pad + root.accBlock + root.preH + root.gap + root.hlRow * (root.rowH + root.rowGap)
            width: parent.width - root.pad * 2
            height: root.rowH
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
                readonly property real want: 12 + 24 + 10 + txt.implicitWidth + 14 + (hl ? 12 + spaceCap.width : 0)
                property real enter: 1

                x: root.pad
                y: root.pad + root.accBlock + root.preH + root.gap + index * (root.rowH + root.rowGap)
                width: panel.width - root.pad * 2
                height: root.rowH
                visible: active
                opacity: root.pickIdx >= 0 && !picked ? 0.22 : 1
                Behavior on opacity { NumberAnimation { duration: root.dur(120); easing.type: Easing.OutCubic } }

                onWantChanged: root.setWidth(index, active ? want : 0)
                onActiveChanged: root.setWidth(index, active ? want : 0)
                // 只有原本是空的行(新一轮,或列表变长)播错开的入场;只是候选变了的行原地换,短暂淡入,
                // 所以快速打字时整个列表不会闪。
                property bool soft: false
                property bool hadLabel: false
                onLabelChanged: {
                    var had = hadLabel
                    hadLabel = label !== ""
                    if (label === "") return
                    if (root.calm) { enter = 1; return }
                    enterRow.stop(); settleRow.stop()
                    if (had) { soft = true; enter = 0.78; settleRow.restart() }
                    else { soft = false; enter = 0; enterRow.restart() }
                }
                SequentialAnimation {
                    id: enterRow
                    PauseAnimation { duration: root.entering ? 50 + row.index * 36 : row.index * 14 }
                    NumberAnimation { target: row; property: "enter"; to: 1; duration: root.entering ? 420 : 170; easing.type: Easing.OutExpo }
                }
                NumberAnimation { id: settleRow; target: row; property: "enter"; to: 1; duration: 110; easing.type: Easing.OutCubic }

                Item {
                    anchors.fill: parent
                    opacity: row.enter
                    transform: Translate { y: row.soft ? 0 : (1 - row.enter) * (root.entering ? 12 : 5) }
                    scale: row.picked ? 1.025 : 1
                    Behavior on scale { NumberAnimation { duration: root.dur(190); easing.type: Easing.OutBack } }

                    Rectangle {   // 选中的行变实心
                        anchors.fill: parent
                        radius: 11
                        visible: row.picked
                        color: root.pal.accent
                    }
                    Rectangle {   // 数字徽标:高亮行是实心强调色,其他行只有数字
                        x: 12; width: 24; height: 24; radius: 8
                        anchors.verticalCenter: parent.verticalCenter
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
                        width: Math.max(0, parent.width - x - 14 - (row.hl ? 12 + spaceCap.width : 0))
                        anchors.verticalCenter: parent.verticalCenter
                        text: row.label
                        elide: Text.ElideRight
                        maximumLineCount: 1
                        font.family: root.pal.family
                        font.pixelSize: Math.round(root.fs)
                        font.weight: row.hl ? Font.Medium : Font.Normal
                        color: row.picked ? root.pal.onAccent : (row.hl ? root.pal.hlText : root.pal.text)
                        Behavior on color { ColorAnimation { duration: root.dur(100) } }
                    }
                    Rectangle {   // 空格会确认高亮的候选:在那一行上说明
                        id: spaceCap
                        visible: row.hl
                        width: spaceText.implicitWidth + 14; height: 20; radius: 6
                        anchors.verticalCenter: parent.verticalCenter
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

        // 页码,只有多页时显示
        Text {
            visible: root.pageTotal > 1 && !root.strip
            x: panel.width - root.pad - 12 - width
            y: root.footTop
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
        Accessible.name: "语音输入:" + root.stateLabel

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
        alphaEach: 0.07
        opacity: capsule.opacity
        scale: capsule.scale
        transformOrigin: capsule.transformOrigin
    }

    // ================= 多引擎:每个引擎一条通道,或结果不一致时的选择卡 =================
    // 数据来自 ui.voiceLanes(通道,JSON 数组)和 ui.voiceChoice(选择卡,JSON 对象),由 Rust 一侧从 Scene 算出(view.rs)。
    // 单引擎时两者都是空的:这一段不出现,胶囊照旧。选择卡取代通道视图。
    readonly property string warnHex: "#ffc266"        // 有改动的字(琥珀)
    readonly property string goodHex: "#6ee0a0"        // 已就绪、高亮的项
    function parseList(s) { if (s === "") return []; try { return JSON.parse(s) } catch (e) { return [] } }
    readonly property var laneList: parseList(ui.voiceLanes)
    readonly property var choiceData: {
        if (ui.voiceChoice === "") return null
        try { return JSON.parse(ui.voiceChoice) } catch (e) { return null }
    }
    readonly property bool choiceOn: choiceData !== null
    readonly property bool laneOn: !choiceOn && laneList.length >= 2
    readonly property bool multiWanted: ui.voiceVisible && (choiceOn || laneOn)
    property bool multiShown: false             // 面板还在屏幕上(含离场动画)
    property real mAppear: 0                    // 入场弹簧 / 离场淡出
    property var fullRows: ({})                 // 选择卡:哪些行显示全文
    property real cdLeft: 0                     // 倒计时剩余毫秒(界面自己的时钟)
    property real cdAt: 0                       // 收到这个选择 Scene 的本地时刻(Date.now)
    readonly property bool counting: multiShown && choiceOn && choiceData.cdTotal > 0
    readonly property real multiW: Math.min(640, Math.max(Screen.width, 480) - 64)
    readonly property real mPad: 20
    readonly property real mHeadH: 44
    readonly property real mBodyW: multiW - 2 * mPad
    readonly property real multiBoxH: mPad + mHeadH + mBody.implicitHeight + (choiceOn ? 14 + 28 : 0) + mPad
    readonly property int readyLanes: laneOn ? countState("ready") : 0
    readonly property string multiTitle: choiceOn ? "选择更合适的结果" : (countState("listen") > 0 ? "聆听中" : "识别中")
    readonly property string countdownText: counting ? Math.ceil(cdLeft / 1000) + " 秒后自动选用 " + choiceData.auto : ""

    function countState(s) { var n = 0; for (var i = 0; i < laneList.length; ++i) if (laneList[i].state === s) ++n; return n }
    function laneStateText(s) {
        return s === "listen" ? "聆听" : s === "recognizing" ? "识别" : s === "ready" ? "就绪"
             : s === "no_speech" ? "没听清" : s === "failed" ? "不可用" : ""
    }
    function mixInk(c, f) { return Qt.rgba(ink.r + (c.r - ink.r) * f, ink.g + (c.g - ink.g) * f, ink.b + (c.b - ink.b) * f, 1) }
    function marksHtml(segs) {
        var out = ""
        for (var i = 0; i < segs.length; ++i) {
            var sg = segs[i]
            out += sg[1] === "d" ? '<font color="' + warnHex + '"><u>' + esc(sg[0]) + '</u></font>' : esc(sg[0])
        }
        return out
    }
    function toggleFull(i) { var f = Object.assign({}, fullRows); f[i] = !(f[i] === true); fullRows = f }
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
    function closeMulti() { mEnter.stop(); mExit.stop(); multiShown = false; mAppear = 0; fullRows = ({}); cdLeft = 0 }

    Shadow {
        anchors.fill: undefined
        x: multi.x; y: multi.y; width: multi.width; height: multi.height
        visible: root.multiShown
        radiusOf: 22
        alphaEach: 0.07
        opacity: multi.opacity
        scale: multi.scale
        transformOrigin: multi.transformOrigin
    }
    Rectangle {
        id: multi
        visible: root.multiShown
        x: root.vpad
        y: root.vpad + (1 - Math.min(root.mAppear, 1)) * 14
        width: root.multiW
        height: root.multiBoxH
        radius: 22
        color: root.ink
        opacity: Math.min(1, root.mAppear * 1.8)
        scale: 0.95 + 0.05 * Math.min(root.mAppear, 1.04)
        transformOrigin: Item.Top
        Accessible.role: Accessible.StaticText
        Accessible.name: root.multiTitle

        // 标题行:圆点、状态(选择卡时是"选择更合适的结果")、倒计时文字;右边是处数,或已就绪的通道数
        Item {
            id: mHead
            x: root.mPad; y: root.mPad
            width: root.mBodyW; height: root.mHeadH
            Rectangle {
                id: mOrb
                x: 0; y: (parent.height - 10) / 2
                width: 10; height: 10; radius: 5
                color: root.choiceOn || root.readyLanes > 0 ? root.paper : root.live
                opacity: root.choiceOn ? 1 : 0.6 + 0.4 * Math.abs(Math.sin(root.t * 3.2))
            }
            Text {
                id: mTitle
                x: 22; y: (parent.height - height) / 2
                text: root.multiTitle
                color: root.paper
                font.family: root.pal.family; font.pixelSize: 15; font.weight: Font.Medium
            }
            Text {
                id: mCount
                x: mTitle.x + mTitle.width + 12; y: (parent.height - height) / 2
                visible: root.counting
                text: root.countdownText
                color: root.warnHex
                font.family: root.pal.family; font.pixelSize: 13
            }
            Text {
                id: mRight
                anchors.right: parent.right
                y: (parent.height - height) / 2
                text: root.choiceOn ? (root.choiceData.differences > 0 ? root.choiceData.differences + " 处不同" : "")
                                    : root.readyLanes + "/" + root.laneList.length + " 已就绪" + (root.readyLanes > 0 ? " · 点击选用" : "")
                color: root.choiceOn ? root.warnHex : root.vmute
                font.family: root.pal.family; font.pixelSize: 13
            }
            Rectangle {   // 倒计时细条,随剩余时间缩短
                visible: root.counting
                x: 0; y: parent.height - 2
                height: 2
                width: parent.width * (root.choiceOn ? root.clamp(root.cdLeft / Math.max(1, root.choiceData.cdTotal), 0, 1) : 0)
                color: root.warnHex
            }
        }

        // 通道(每个引擎一条)或选择卡的各行
        Column {
            id: mBody
            x: root.mPad; y: root.mPad + root.mHeadH
            width: root.mBodyW
            spacing: 8
            Repeater {
                model: root.laneOn ? root.laneList : []
                delegate: Rectangle {
                    id: lane
                    required property var modelData
                    required property int index
                    readonly property color hue: Qt.color(modelData.color)
                    readonly property bool failed: modelData.state === "failed"
                    readonly property bool ready: modelData.state === "ready"
                    width: mBody.width
                    height: Math.max(72, laneTxt.implicitHeight + 24)
                    radius: 16
                    color: root.mixInk(hue, 0.13)
                    border.width: 1
                    border.color: Qt.alpha(hue, ready ? 0.85 : 0.5)
                    opacity: failed ? 0.55 : 1

                    Text {   // 引擎名,用它的颜色
                        x: 16; y: 12
                        text: lane.modelData.name
                        color: lane.hue
                        font.family: root.pal.family; font.pixelSize: 14; font.weight: Font.Medium
                    }
                    Item {   // 状态:聆听是跳动的条,识别是三个点,就绪、没听清、不可用是一个符号加字
                        id: st
                        x: 16; y: 36
                        width: 130; height: 18
                        Repeater {
                            model: 4
                            Rectangle {
                                required property int index
                                visible: lane.modelData.state === "listen"
                                x: index * 4
                                width: 2; radius: 1
                                color: lane.hue
                                height: 4 + 9 * Math.abs(Math.sin(root.t * 4 + index * 0.9))
                                y: (st.height - height) / 2
                            }
                        }
                        Repeater {
                            model: 3
                            Rectangle {
                                required property int index
                                visible: lane.modelData.state === "recognizing"
                                x: index * 5; y: (st.height - height) / 2
                                width: 3; height: 3; radius: 1.5
                                color: lane.hue
                                opacity: 0.3 + 0.7 * Math.abs(Math.sin(root.t * 3 + index * 1.1))
                            }
                        }
                        Text {
                            visible: lane.ready || lane.failed || lane.modelData.state === "no_speech"
                            x: 0; y: (st.height - height) / 2
                            text: lane.ready ? "✓" : (lane.failed ? "×" : "–")
                            color: lane.ready ? root.goodHex : root.vmute
                            font.family: root.pal.family; font.pixelSize: 13
                        }
                        Text {
                            x: 22; y: (st.height - height) / 2
                            text: root.laneStateText(lane.modelData.state)
                            color: lane.ready ? root.goodHex : root.vmute
                            font.family: root.pal.family; font.pixelSize: 12
                        }
                    }
                    Text {   // 三个引擎以上:每条通道说它与其他通道有几处不同
                        visible: root.laneList.length >= 3 && lane.modelData.diffs !== null && lane.modelData.diffs > 0
                        x: 16; y: 56
                        text: lane.modelData.diffs + " 处不同"
                        color: root.warnHex
                        font.family: root.pal.family; font.pixelSize: 11
                    }
                    Text {   // 草稿或最终文字;与其他通道读得不同的字加琥珀色下划线
                        id: laneTxt
                        x: 16 + 136; y: 14
                        width: lane.width - (16 + 136) - 16
                        text: root.marksHtml(lane.modelData.marks)
                        textFormat: Text.StyledText
                        wrapMode: Text.WrapAnywhere
                        font.family: root.pal.family
                        font.pixelSize: 17
                        lineHeightMode: Text.FixedHeight
                        lineHeight: 26
                        color: lane.failed ? root.vmute : root.paper
                    }
                }
            }
            Repeater {
                model: root.choiceOn ? root.choiceData.rows : []
                delegate: Rectangle {
                    id: crow
                    required property var modelData
                    required property int index
                    readonly property bool hl: index === root.choiceData.highlight
                    readonly property bool showFull: root.fullRows[index] === true
                    readonly property color hue: Qt.color(modelData.color)
                    width: mBody.width
                    height: Math.max(64, flow.height + 22)
                    radius: 16
                    color: root.mixInk(hue, hl ? 0.2 : 0.12)
                    border.width: hl ? 2 : 1
                    border.color: hl ? root.goodHex : Qt.alpha(hue, 0.5)

                    // 整行可点:点击即确认这一项(前端转成 SpeechChoose 确认)。先于全文按钮,所以按钮在上面。
                    MouseArea { anchors.fill: parent; onClicked: ui.choicePick(crow.index) }

                    Rectangle {   // 编号:高亮的项是实心的就绪绿
                        x: 14; y: 12
                        width: 22; height: 22; radius: 7
                        color: crow.hl ? root.goodHex : Qt.alpha(crow.hue, 0.25)
                        Text {
                            anchors.centerIn: parent
                            text: crow.index + 1
                            color: crow.hl ? root.ink : root.paper
                            font.family: root.pal.family; font.pixelSize: 13; font.weight: Font.Medium
                        }
                    }
                    Text {   // 引擎名(合并的项连起来)
                        x: 14 + 22 + 8; y: 14
                        width: 110
                        elide: Text.ElideRight
                        text: crow.modelData.name
                        color: crow.hue
                        font.family: root.pal.family; font.pixelSize: 13; font.weight: Font.Medium
                    }
                    Text {   // 这一项与其他项有几处不同
                        x: 14; y: 40
                        visible: crow.modelData.diffs > 0
                        text: crow.modelData.diffs + " 处不同"
                        color: root.warnHex
                        font.family: root.pal.family; font.pixelSize: 12
                    }
                    Flow {   // 文字:改动的字加琥珀色框和下划线,其余只保留改动两边的几个字("…" 代替其余)
                        id: flow
                        x: 150; y: 11
                        width: crow.width - 150 - 80
                        Repeater {
                            model: crow.showFull ? crow.modelData.full : crow.modelData.fold
                            delegate: Item {
                                id: cellItem
                                required property var modelData
                                required property int index
                                readonly property bool isDiff: modelData[0] === "d"
                                readonly property real slot: isDiff ? (root.choiceData.cols[index] || 0) * 17 : 0
                                width: Math.max(slot, lbl.implicitWidth + (isDiff ? 10 : 0))
                                height: 28
                                Rectangle {   // 改动的字的框(只在改动格子上)
                                    visible: cellItem.isDiff
                                    anchors.fill: parent
                                    anchors.topMargin: 2; anchors.bottomMargin: 2
                                    radius: 6
                                    color: Qt.alpha(root.warnHex, 0.14)
                                    border.width: 1
                                    border.color: Qt.alpha(root.warnHex, 0.6)
                                }
                                Text {
                                    id: lbl
                                    anchors.centerIn: parent
                                    text: cellItem.modelData[1]
                                    color: cellItem.isDiff ? root.warnHex : (crow.hl ? root.paper : Qt.alpha(root.paper, 0.6))
                                    font.underline: cellItem.isDiff
                                    font.family: root.pal.family; font.pixelSize: 17
                                }
                            }
                        }
                    }
                    Rectangle {   // 全文 / 差异聚焦
                        x: crow.width - width - 14
                        y: (crow.height - height) / 2
                        width: pillT.implicitWidth + 16; height: 20; radius: 6
                        color: Qt.rgba(0, 0, 0, 0.25)
                        Text {
                            id: pillT
                            anchors.centerIn: parent
                            text: crow.showFull ? "差异聚焦" : "全文"
                            color: root.paper
                            font.family: root.pal.family; font.pixelSize: 11; font.weight: Font.Medium
                        }
                        MouseArea { anchors.fill: parent; onClicked: root.toggleFull(crow.index) }
                    }
                }
            }
        }

        // 选择卡的按键提示(按键由前端处理,这里只是告诉人怎么按)
        component KeyChip: Rectangle {
            property string label: ""
            width: keyT.implicitWidth + 12; height: 18; radius: 5
            color: "#2b3038"
            Text {
                id: keyT
                anchors.centerIn: parent
                text: parent.label
                color: root.vmute
                font.family: root.pal.family; font.pixelSize: 11; font.weight: Font.Medium
            }
        }
        Item {
            id: mFoot
            visible: root.choiceOn
            x: root.mPad; y: mBody.y + mBody.height + 14
            width: root.mBodyW; height: 28
            Row {
                spacing: 5
                anchors.verticalCenter: parent.verticalCenter
                Repeater {
                    model: root.choiceOn ? root.choiceData.rows.length : 0
                    delegate: KeyChip { required property int index; label: String(index + 1) }
                }
                Text { text: "选择"; color: root.vmute; font.family: root.pal.family; font.pixelSize: 11; leftPadding: 2; rightPadding: 10; anchors.verticalCenter: parent.verticalCenter }
                KeyChip { label: "↑↓" }
                Text { text: "切换"; color: root.vmute; font.family: root.pal.family; font.pixelSize: 11; leftPadding: 2; rightPadding: 10; anchors.verticalCenter: parent.verticalCenter }
                KeyChip { label: "Enter" }
                Text { text: "确认"; color: root.vmute; font.family: root.pal.family; font.pixelSize: 11; leftPadding: 2; anchors.verticalCenter: parent.verticalCenter }
            }
            Row {
                anchors.right: parent.right
                spacing: 5
                anchors.verticalCenter: parent.verticalCenter
                Text { text: "都不使用"; color: root.vmute; font.family: root.pal.family; font.pixelSize: 11; anchors.verticalCenter: parent.verticalCenter }
                KeyChip { label: "Esc" }
            }
        }
    }

    // ================= 能力状态提示 =================
    Rectangle {
        visible: root.noticeShown
        x: root.voiceShown || root.multiShown ? (root.width - width) / 2 : root.shadowPad
        y: root.multiShown ? root.multiBoxH + 2 * root.vpad
         : root.voiceShown ? root.voiceBoxH + 2 * root.vpad : root.shadowPad + (root.cardShown ? root.panelH + 12 : 0)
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
