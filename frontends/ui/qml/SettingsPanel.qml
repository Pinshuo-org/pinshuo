import QtQuick
import pinshuo.ui

// Settings panel: page list and search on the left, the groups of the current page on the right, one card per group and one setting per row. Changes take effect and are written to the file immediately.
// Ported from the QML of Taijie's taijie-settings (the colors, layout and row styles are kept); the differences are only these:
//   - The data comes from SettingsBridge (src/settings_panel.rs) as JSON properties; `backend` below unpacks them, and the rest of the code reads backend.* the way Taijie's does.
//   - No QtQuick.Layouts: layout uses Column / Row / Flow and explicit widths. Layouts is a separate QML module (another package on Debian), and using it would add one more
//     package dependency; here only QtQuick is used. Taijie's English Practice form and statistics page have no counterpart in Pinshuo, so they were not carried over.
//   - Snapshot mode (--settings-snapshot): the window shows itself, renders each page and one change in turn, and the PNGs and state are written to the snapshot directory.
Window {
    id: win
    // An ordinary top-level window: title bar with minimise, maximise and close, resizable on every edge. The flags are spelled out so a
    // window manager that hides the buttons by default (some tiling setups) is still told that this window may be minimised and maximised.
    flags: Qt.Window | Qt.WindowTitleHint | Qt.WindowSystemMenuHint | Qt.WindowMinMaxButtonsHint | Qt.WindowCloseButtonHint
    width: 1180
    height: 780
    minimumWidth: 520
    minimumHeight: 420
    visible: false
    color: win.paper
    title: "拼说设置"

    // ---- responsive layout: everything below reads only the window width, so resizing or maximising re-flows the page live ----
    // compact: the page list moves from a left sidebar to a header strip above the page (narrow windows).
    // The page column is capped (so lines stay readable on a maximised window) and, once it is wide enough, the groups flow into two columns.
    readonly property bool compact: win.width < 700
    readonly property real sideWidth: win.compact ? win.width : (win.width >= 1000 ? 220 : 188)
    readonly property real paneWidth: win.compact ? win.width : win.width - win.sideWidth
    readonly property real pageMargin: win.compact ? 20 : 32
    readonly property real pageMax: win.paneWidth >= 900 ? 960 : (win.paneWidth >= 760 ? 700 : 620)
    readonly property real pageWidth: Math.max(240, Math.min(win.pageMax, win.paneWidth - 2 * win.pageMargin))
    // A page that holds the gallery editor takes the whole width: its grid and editor do not fit in half of it.
    readonly property int columns: win.pageWidth >= 820 && !win.lifeMode && !win.hasControl(win.shown, "gallery") ? 2 : 1
    readonly property real columnGap: 20

    // palette: comes from the theme system (theme.rs `panel_palette`), the same theme and light/dark choice the candidate card and the toolbar use,
    // so it changes the moment the choice is made. paper is the page, side the second neutral layer, well the sunken one, card the raised surface;
    // ink is also the fill of a selected chip or an "on" switch, so inkMute is quiet text on that fill and faint the outline and knob of an "off" switch.
    // The fallbacks are the old warm paper, used only until the first palette arrives.
    readonly property var pal: {
        try { return JSON.parse(panel.panelTheme) } catch (e) { return ({}) }
    }
    readonly property color paper: pal.paper || "#f2f0ea"
    readonly property color side: pal.side || "#e8e5db"
    readonly property color well: pal.well || "#e3e0d5"
    readonly property color card: pal.card || "#fffdf8"
    readonly property color ink: pal.ink || "#17191d"
    readonly property color mute: pal.mute || "#625f58"
    readonly property color line: pal.line || "#d9d5c9"
    readonly property color hover: pal.hover || "#dedbd0"
    readonly property color inkMute: pal.inkMute || "#a9a79f"
    readonly property color faint: pal.faint || "#7a776e"
    readonly property color good: pal.good || "#6ee0a0"
    readonly property color bad: pal.bad || "#b3382c"
    readonly property color live: pal.live || "#ff6a55"

    SettingsBridge { id: panel }

    // A miniature candidate card in one theme variant: sw holds the real colours the card is drawn with (theme.rs), so what
    // the sample shows is what the card will look like. The highlighted row has the accent badge, the second row the quiet one.
    component MiniCard: Rectangle {
        id: mc
        property var sw: ({})
        width: 62
        height: 54
        radius: 8
        color: mc.sw.surface
        border.width: 1
        border.color: Qt.alpha(mc.sw.mute, 0.4)
        Column {
            x: 5
            y: 5
            spacing: 3
            Rectangle {
                width: mc.width - 10
                height: 20
                radius: 5
                color: mc.sw.hl
                Rectangle {
                    x: 3
                    y: 3
                    width: 14
                    height: 14
                    radius: 4
                    color: mc.sw.accent
                    Text { anchors.centerIn: parent; text: "1"; color: mc.sw.onAccent; font.pixelSize: 10; font.weight: Font.Bold }
                }
                Text { x: 22; anchors.verticalCenter: parent.verticalCenter; text: "拼说"; color: mc.sw.hlText; font.pixelSize: 11 }
            }
            Item {
                width: mc.width - 10
                height: 20
                Text { x: 6; anchors.verticalCenter: parent.verticalCenter; text: "2"; color: mc.sw.mute; font.pixelSize: 10 }
                Text { x: 22; anchors.verticalCenter: parent.verticalCenter; text: "品说"; color: mc.sw.text; font.pixelSize: 11 }
            }
        }
    }

    // Shared by the voice and vocabulary pages. Inline components receive the colours as properties.
    component LineInput: Rectangle {
        id: vi
        property alias text: input.text
        readonly property bool editing: input.activeFocus
        property string hint: ""
        property string label: ""
        // A secret (an API key) is shown as dots, with a button on the right that shows it as text and hides it again. It is hidden every time the page is built.
        property bool secret: false
        property bool revealed: false
        property color ink: "#17191d"
        property color paper: "#f2f0ea"
        property color line: "#d9d5c9"
        property color mute: "#625f58"
        signal submitted()
        signal edited()
        function focusInput() { input.forceActiveFocus() }
        height: 34
        radius: 8
        color: vi.paper
        border.width: 1
        border.color: input.activeFocus ? vi.ink : vi.line
        // Plain TextInput, not QtQuick.Controls (see the search box)
        TextInput {
            id: input
            anchors.fill: parent
            anchors.leftMargin: 10
            anchors.rightMargin: vi.secret ? 58 : 10
            verticalAlignment: TextInput.AlignVCenter
            color: vi.ink
            font.pixelSize: 14
            clip: true
            echoMode: vi.secret && !vi.revealed ? TextInput.Password : TextInput.Normal
            selectByMouse: true
            selectionColor: vi.ink
            selectedTextColor: vi.paper
            onAccepted: vi.submitted()
            onTextEdited: vi.edited()
            Accessible.role: Accessible.EditableText
            Accessible.name: vi.label
            Text {
                anchors.verticalCenter: parent.verticalCenter
                visible: input.text === "" && !input.inputMethodComposing
                text: vi.hint
                color: vi.mute
                font: input.font
            }
        }
        Text {
            id: revealButton
            visible: vi.secret
            anchors.right: parent.right
            anchors.rightMargin: 10
            anchors.verticalCenter: parent.verticalCenter
            text: vi.revealed ? "隐藏" : "显示"
            color: vi.mute
            font.pixelSize: 13
            font.underline: revealArea.containsMouse
            Accessible.role: Accessible.Button
            Accessible.name: (vi.revealed ? "隐藏" : "显示") + vi.label
            MouseArea {
                id: revealArea
                anchors.fill: parent
                anchors.margins: -6
                hoverEnabled: true
                cursorShape: Qt.PointingHandCursor
                onClicked: vi.revealed = !vi.revealed
            }
        }
    }

    // A small cross that removes the thing it sits on (two crossed bars, like the one in the search box).
    component Cross: Item {
        id: cx
        property color tint: "#625f58"
        property string label: ""
        signal clicked()
        width: 18
        height: 18
        Accessible.role: Accessible.Button
        Accessible.name: cx.label
        Rectangle { anchors.centerIn: parent; width: 9; height: 1.5; rotation: 45; color: cx.tint }
        Rectangle { anchors.centerIn: parent; width: 9; height: 1.5; rotation: -45; color: cx.tint }
        MouseArea { anchors.fill: parent; anchors.margins: -3; cursorShape: Qt.PointingHandCursor; onClicked: cx.clicked() }
    }

    // Qt 6 Flickable's default wheel step is small on desktop mice; scale discrete angleDelta while keeping touchpad pixelDelta 1:1.
    // Nested Flickables set bubbleAtBounds: true so scrolling at bounds or when not overflowing passes through to the page.
    component WheelBoost: WheelHandler {
        id: wb
        required property Flickable flickable
        property real step: 1.8
        property bool bubbleAtBounds: false
        target: null
        onWheel: function (event) {
            var maxY = Math.max(0, wb.flickable.contentHeight - wb.flickable.height);
            if (maxY <= 0) {
                event.accepted = !wb.bubbleAtBounds;
                return;
            }
            var dy = event.pixelDelta.y !== 0 ? event.pixelDelta.y : event.angleDelta.y * wb.step;
            if (dy === 0) {
                event.accepted = false;
                return;
            }
            var nextY = Math.max(0, Math.min(maxY, wb.flickable.contentY - dy));
            if (wb.bubbleAtBounds && Math.abs(nextY - wb.flickable.contentY) < 0.5) {
                event.accepted = false;
                return;
            }
            wb.flickable.contentY = nextY;
            event.accepted = true;
        }
    }

    // snapshot mode only: open the "batch add" area of the vocabulary lists so it can be looked at
    property bool snapshotBulk: false
    property var vocabLists: ({})   // key -> the list's Flickable, so the snapshot can scroll it and read how far it got

    // The bridge hands over JSON text; this unpacks it so the rest reads backend.pages, backend.values, ... as in Taijie's panel.
    QtObject {
        id: backend
        function parse(text, fallback) {
            try { return JSON.parse(text) } catch (e) { return fallback }
        }
        readonly property var pages: backend.parse(panel.pagesJson, [])
        readonly property var values: backend.parse(panel.valuesJson, {})
        readonly property var overrides: backend.parse(panel.overridesJson, {})
        readonly property var screens: backend.parse(panel.screensJson, [])
        readonly property var screenOrder: backend.parse(panel.screenOrderJson, [])
        readonly property var hooks: backend.parse(panel.hooksJson, ({ known: false }))
        readonly property string notice: panel.notice
        readonly property bool failed: panel.failed
        function setValue(key, value) { panel.setValue(key, value) }
        function toggleScreen(number) { panel.toggleScreen(number) }
        function removeScreenToken(index) { panel.removeScreenToken(index) }
        function clearScreens() { panel.clearScreens() }
        function vocabAdd(key, first, second) { panel.vocabAdd(key, first, second) }
        function vocabRemove(key, id, sub) { panel.vocabRemove(key, id, sub) }
        function vocabImport(key, text) { panel.vocabImport(key, text) }
    }

    property string pageId: backend.pages.length > 0 ? backend.pages[0].id : ""
    property string lifecycleStage: "overview"
    property string query: ""
    property real lifecyclePulseStartY: 0
    property real lifecyclePulseEndY: 0
    property real lifecyclePulseProgress: 0
    property real lifecyclePulseOpacity: 0
    property real lifecyclePulseArrival: 0
    property int lifecyclePulseDuration: 260
    property real detailOffsetY: 0
    property real detailOpacity: 1
    property bool flash: false         // "已保存" (Saved) is showing
    readonly property bool searching: win.query.trim() !== ""
    readonly property var shown: win.computeShown(win.pageId, win.query, win.lifecycleStage)
    readonly property var current: win.pageById(win.pageId)
    readonly property var lifecycleMeta: (win.current && win.current.lifecycle) || null
    // The lifecycle page is a vertical timeline (stages and the hooks on them, top to bottom in the order an utterance passes them); the settings of the picked position fill the pane beside it.
    // lifecycleStage holds the id of the picked position: "overview" (everything), a stage, a hook or tap, or "appearance".
    readonly property bool lifeMode: !win.searching && !!win.lifecycleMeta
    readonly property bool splitLife: win.pageWidth >= 700     // timeline and settings side by side; narrower, the timeline sits above the settings
    readonly property real timelineWidth: 288
    function stageById(id) {
        var meta = win.lifecycleMeta;
        if (!meta) return null;
        for (var i = 0; i < meta.stages.length; i++)
            if (meta.stages[i].id === id) return meta.stages[i];
        return null;
    }
    function nodeById(id) {
        var meta = win.lifecycleMeta;
        if (!meta || !meta.nodes) return null;
        for (var i = 0; i < meta.nodes.length; i++)
            if (meta.nodes[i].id === id && meta.nodes[i].kind !== "stage") return meta.nodes[i];
        return null;
    }
    // What the head of the settings pane says about the picked position (null for the overview and the appearance view).
    readonly property var activeHead: {
        var id = win.lifecycleStage;
        if (!win.lifecycleMeta || id === "overview" || id === "appearance") return null;
        var st = win.stageById(id);
        if (st) return { title: st.name + " · " + st.eng, line: (st.side === "frontend" ? "前端" : "Gateway") + " 的阶段", summary: st.summary, outcomes: st.outcomes || [], skipTo: st.skipTo || [] };
        var nd = win.nodeById(id);
        if (!nd) return null;
        var on = win.stageById(nd.stage);
        return { title: nd.name, line: "在「" + (on ? on.name : "") + "」阶段 · " + (nd.side === "frontend" ? "前端" : "Gateway") + " · " + (nd.kind === "tap" ? "旁路，只旁观，不改文字" : "在主线上，会处理文字"), summary: nd.summary, outcomes: [], skipTo: [] };
    }
    // A master switch that is not on makes what depends on it void (`requires` names it).
    function masterOff(key) { return !!key && backend.values[key] !== "on"; }
    function gated(entry) { return !!entry && !!entry.requires && win.masterOff(entry.requires.key); }
    function toggleOn(t) {
        if (!t || win.masterOff(t.requires)) return false;
        var v = backend.values[t.key];
        return v !== undefined && v !== t.off;
    }
    function toggleFlip(t) {
        if (!t || win.masterOff(t.requires)) return;
        if (win.toggleOn(t)) { backend.setValue(t.key, t.off); return; }
        var on = "on";
        if (t.onFrom) on = String(backend.values[t.onFrom] || "").split(",")[0] || "zh-en";   // the direction list's first item
        backend.setValue(t.key, on);
    }
    function skipNames(ids) {
        var out = [];
        for (var i = 0; i < ids.length; i++) { var st = win.stageById(ids[i]); out.push(st ? st.name + " " + st.eng : ids[i]); }
        return out.join("、");
    }
    // A pick on the timeline: the settings pane follows. Stacked under the timeline the pane is scrolled into view; beside it the page only moves up when the pane's head is out of sight.
    function pick(id) {
        win.lifecycleStage = id;
        if (win.lifecycleMeta && id !== "overview" && id !== "appearance") {
            Qt.callLater(function () {
                var first = nodeRepeater.itemAt(0);
                var target = null;
                for (var i = 0; i < nodeRepeater.count; i++) {
                    var candidate = nodeRepeater.itemAt(i);
                    if (candidate && !candidate.isBoundary && candidate.modelData.id === id) { target = candidate; break; }
                }
                if (first && target) {
                    var startY = first.y + first.centerY;
                    var endY = target.y + target.centerY;
                    var span = Math.max(0, endY - startY);
                    win.lifecyclePulseStartY = startY;
                    win.lifecyclePulseEndY = endY;
                    win.lifecyclePulseDuration = span <= 1 ? 40 : Math.max(120, Math.min(320, Math.round(span * 0.55)));
                    win.lifecyclePulseProgress = 0;
                    win.lifecyclePulseOpacity = 0.95;
                    win.lifecyclePulseArrival = 0;
                    lifecyclePulse.restart();
                }
            });
        } else {
            lifecyclePulse.stop();
            win.lifecyclePulseProgress = 0;
            win.lifecyclePulseOpacity = 0;
            win.lifecyclePulseArrival = 0;
        }
        Qt.callLater(function () {
            win.detailOffsetY = 0;
            var top = Math.max(0, detail.mapToItem(flick.contentItem, 0, 0).y - 12);
            var most = Math.max(0, flick.contentHeight - flick.height);
            if (!win.splitLife) flick.contentY = Math.min(top, most);
            else if (flick.contentY > top) flick.contentY = top;
            if (win.lifeMode) detailEnter.restart();
        });
    }

    function hookConfigured(resource) {
        if (!resource) return true;
        if (!backend.hooks || !backend.hooks.known) return true;
        if (resource === "export_listen") return !!backend.hooks.exportConfigured;
        if (resource === "speech_audio_retain_dir") return !!backend.hooks.audioRetentionConfigured;
        if (resource === "speech_corpus") return !!backend.hooks.evalCorpusConfigured;
        return true;
    }

    function hookStateNote(entry) {
        var ex = entry && entry.extra;
        if (!ex || !ex.hook) return "";
        if (ex.kind === "inline" && ex.stage === "committed") return "";
        if (!backend.hooks || !backend.hooks.known) return "Gateway 离线或版本较旧：开关暂存本机配置目录，连上后生效。";
        if (ex.resource && !win.hookConfigured(ex.resource)) return "底层未配置：请先在 gateway.toml 设置 " + ex.resource + " 并重启 Gateway。";
        if (!backend.hooks.settingsDirConfigured) return "Gateway 未挂载 settings_dir：本地修改暂不会覆盖 gateway.toml。";
        return "";
    }

    // Running totals the Gateway counts for the two outcomes only the frontend sees (the outcome-statistics tap); "" when unknown or switched off.
    // The page's own lifecycle says whose totals it shows: the voice ones or the pinyin ones (decision 0071), counted apart.
    function outcomeCount(id) {
        var h = backend.hooks;
        if (!h || !h.known || !h.outcomeStatsEnabled) return "";
        var pinyin = !!win.lifecycleMeta && win.lifecycleMeta.counts === "pinyin";
        if (id === "settled") return " " + (pinyin ? h.pinyinSettledTotal : h.voiceSettledTotal);
        if (id === "undone") return " " + (pinyin ? h.pinyinUndoneTotal : h.voiceUndoneTotal);
        return "";
    }

    function outcomeName(id) {
        var meta = win.lifecycleMeta;
        if (!meta) return id;
        for (var i = 0; i < meta.outcomes.length; i++)
            if (meta.outcomes[i].id === id) return meta.outcomes[i].name + (meta.outcomes[i].unreached ? "（未接通）" : "");
        return id;
    }

    function screenList() {
        var screens = Qt.application.screens, out = [];
        for (var i = 0; i < screens.length; i++)
            out.push({ name: screens[i].name, x: screens[i].virtualX, y: screens[i].virtualY, width: screens[i].width, height: screens[i].height });
        return JSON.stringify(out);
    }
    function reload() { panel.reload(win.screenList()); }
    function openPage(id) {
        var pages = backend.pages;
        if (id === "") return;
        // Legacy OpenSettings aliases: voice -> lifecycle overview, vocabulary -> the vocabulary position on the timeline.
        if (id === "voice") { win.pageId = "lifecycle"; win.lifecycleStage = "overview"; flick.contentY = 0; return; }
        if (id === "vocabulary") { win.pageId = "lifecycle"; win.lifecycleStage = "vocab"; flick.contentY = 0; return; }
        for (var i = 0; i < pages.length; i++)
            if (pages[i].id === id) { win.pageId = id; return; }
        if (pages.length > 0) win.pageId = pages[0].id;   // an unknown page opens the first
    }
    // The size the window opens at, for a screen whose usable area is aw x ah: most of the screen, so the page is laid out in full (the
    // sidebar, and two columns from about 1150 px up) without the user dragging anything; capped, because the page column itself is capped.
    function fitSize(aw, ah) {
        return { w: Math.max(win.minimumWidth, Math.round(Math.min(1500, aw * 0.86))), h: Math.max(win.minimumHeight, Math.round(Math.min(1000, ah * 0.86))) };
    }
    // The first time the window opens it is made to fit the screen it opens on; after that the user's own size stays, as closing only hides.
    property bool sized: false
    function reveal() {
        search.text = "";
        if (!win.sized) {
            win.sized = true;
            var aw = Screen.desktopAvailableWidth, ah = Screen.desktopAvailableHeight;
            if (aw > 0 && ah > 0) { var f = win.fitSize(aw, ah); win.width = f.w; win.height = f.h; }
        }
        win.show(); win.raise(); win.requestActivate();
    }

    function pageById(id) {
        var pages = backend.pages;
        for (var i = 0; i < pages.length; i++)
            if (pages[i].id === id) return pages[i];
        return { title: "", summary: "", groups: [], lifecycle: null };
    }

    // The groups on show: the current page's (filtered by lifecycleStage on the lifecycle page), or with a search every group that has a matching entry.
    function computeShown(pid, q, stage) {
        var pages = backend.pages, out = [], needle = q.trim().toLowerCase();
        for (var i = 0; i < pages.length; i++) {
            var p = pages[i];
            if (needle === "" && p.id !== pid) continue;
            for (var j = 0; j < p.groups.length; j++) {
                var g = p.groups[j], hits = [];
                if (needle === "" && p.lifecycle && stage !== "overview" && (g.node || g.stage) !== stage) continue;
                for (var k = 0; k < g.entries.length; k++) {
                    var e = g.entries[k];
                    if (needle === "" || (e.label + " " + e.desc + " " + e.keywords + " " + p.title + " " + g.title).toLowerCase().indexOf(needle) >= 0)
                        hits.push(e);
                }
                if (hits.length > 0)
                    out.push({ title: needle === "" ? g.title : p.title + " · " + g.title, note: needle === "" ? g.note : "", stage: g.stage || "", node: g.node || "", entries: hits });
            }
        }
        return out;
    }

    // Splits the groups on show into `n` columns, keeping their order: each group goes to the currently shorter column (a row of a plain
    // kind counts 1, the tall custom controls 3, a group's title 1). With one column nothing moves.
    function hasControl(groups, control) {
        for (var i = 0; i < groups.length; i++)
            for (var k = 0; k < groups[i].entries.length; k++)
                if (groups[i].entries[k].control === control) return true;
        return false;
    }
    function splitGroups(groups, n) {
        var cols = [], load = [];
        for (var c = 0; c < n; c++) { cols.push([]); load.push(0); }
        var tall = { screens: 1, themes: 1, themeStore: 1, profiles: 1, list: 1, deployment: 1 };
        for (var i = 0; i < groups.length; i++) {
            var w = 1;
            for (var k = 0; k < groups[i].entries.length; k++)
                w += tall[groups[i].entries[k].control] ? 3 : 1;
            var best = 0;
            for (var j = 1; j < n; j++)
                if (load[j] < load[best]) best = j;
            cols[best].push(groups[i]);
            load[best] += w;
        }
        return cols;
    }
    readonly property var shownColumns: win.splitGroups(win.shown, win.columns)

    // The key caps of a key text: "+" joins the keys of a chord, " / " separates alternatives (drawn as a plain slash).
    function keyCaps(text) {
        var out = [], alts = String(text || "").split(" / ");
        for (var i = 0; i < alts.length; i++) {
            if (i > 0) out.push({ sep: true, text: "/" });
            var keys = alts[i].split("+");
            for (var k = 0; k < keys.length; k++) {
                if (k > 0) out.push({ sep: true, text: "+" });
                out.push({ sep: false, text: keys[k] });
            }
        }
        return out;
    }

    onPageIdChanged: { win.lifecycleStage = "overview"; flick.contentY = 0; enter.restart(); }
    onLifecycleStageChanged: { if (!win.lifeMode) flick.contentY = 0; }
    onSearchingChanged: { flick.contentY = 0; enter.restart(); }
    // Closing only hides: the helper stays up for the next request (and for the voice panel and the toolbar).
    onClosing: function (close) { close.accepted = false; win.hide(); }

    Connections {
        target: panel
        function onOpenCountChanged() { win.reload(); win.openPage(panel.page); win.reveal(); }
        function onAppliedCountChanged() { win.flash = true; flashTimer.restart(); }
    }
    Timer { id: flashTimer; interval: 1700; onTriggered: win.flash = false }
    SequentialAnimation {
        id: lifecyclePulse
        ScriptAction { script: { win.lifecyclePulseArrival = 0; } }
        ParallelAnimation {
            NumberAnimation { target: win; property: "lifecyclePulseProgress"; from: 0; to: 1; duration: win.lifecyclePulseDuration; easing.type: Easing.OutCubic }
            NumberAnimation { target: win; property: "lifecyclePulseOpacity"; from: 0.95; to: 0.85; duration: win.lifecyclePulseDuration; easing.type: Easing.OutCubic }
        }
        ScriptAction { script: { win.lifecyclePulseArrival = 1; } }
        ParallelAnimation {
            NumberAnimation { target: win; property: "lifecyclePulseOpacity"; to: 0; duration: 240; easing.type: Easing.InCubic }
            NumberAnimation { target: win; property: "lifecyclePulseArrival"; to: 0; duration: 260; easing.type: Easing.OutCubic }
        }
    }
    ParallelAnimation {
        id: detailEnter
        NumberAnimation { target: win; property: "detailOffsetY"; from: -8; to: 0; duration: 220; easing.type: Easing.OutCubic }
        NumberAnimation { target: win; property: "detailOpacity"; from: 0.72; to: 1; duration: 190; easing.type: Easing.OutCubic }
    }

    Component.onCompleted: {
        panel.start();
        win.reload();
        if (panel.snapshotDir !== "") {
            win.show();
            snapshot.begin();
        }
    }

    Shortcut {
        sequence: "Escape"
        onActivated: { if (win.query !== "") search.text = ""; else win.close(); }
    }
    Shortcut { sequence: "Ctrl+F"; onActivated: search.forceActiveFocus() }
    Shortcut { sequence: "/"; enabled: !search.activeFocus; onActivated: search.forceActiveFocus() }

    // ---- sidebar: title, search, one entry per page ----
    Rectangle {
        id: sidebar
        // Wide: a column on the left. Compact: a header strip over the page (title and search on one line, the pages as chips below).
        x: 0
        y: 0
        width: win.sideWidth
        height: win.compact ? nav.y + nav.height + 12 : win.height
        color: win.side
        Rectangle {
            visible: !win.compact
            anchors.right: parent.right
            width: 1
            height: parent.height
            color: win.line
        }
        Rectangle {
            visible: win.compact
            anchors.bottom: parent.bottom
            width: parent.width
            height: 1
            color: win.line
        }

        Text {
            id: sideTitle
            x: 20
            y: win.compact ? 16 : 18
            text: "设置"
            color: win.ink
            font.pixelSize: 18
            font.weight: Font.DemiBold
        }

        Rectangle {
            id: searchBox
            x: win.compact ? sideTitle.x + sideTitle.width + 16 : 14
            y: win.compact ? 10 : sideTitle.y + sideTitle.height + 14
            width: win.compact ? sidebar.width - x - 14 : sidebar.width - 28
            height: 34
            radius: 8
            color: win.card
            border.width: 1
            border.color: search.activeFocus ? win.ink : win.line
            // Plain TextInput, not QtQuick.Controls: Controls pulls in the KDE Kirigami style and is another QML module to ship.
            TextInput {
                id: search
                anchors.fill: parent
                anchors.leftMargin: 10
                anchors.rightMargin: 30
                verticalAlignment: TextInput.AlignVCenter
                color: win.ink
                font.pixelSize: 14
                clip: true
                selectByMouse: true
                selectionColor: win.ink
                selectedTextColor: win.paper
                onTextChanged: win.query = search.text
                Accessible.role: Accessible.EditableText
                Accessible.name: "搜索设置"
                Text {
                    anchors.verticalCenter: parent.verticalCenter
                    visible: search.text === ""
                    text: "搜索设置"
                    color: win.mute
                    font: search.font
                }
            }
            Item {   // clear button: two crossed bars
                visible: search.text !== ""
                anchors.right: parent.right
                anchors.verticalCenter: parent.verticalCenter
                anchors.rightMargin: 6
                width: 22
                height: 22
                Accessible.role: Accessible.Button
                Accessible.name: "清除搜索"
                Rectangle { anchors.centerIn: parent; width: 10; height: 1.5; rotation: 45; color: win.mute }
                Rectangle { anchors.centerIn: parent; width: 10; height: 1.5; rotation: -45; color: win.mute }
                MouseArea { anchors.fill: parent; cursorShape: Qt.PointingHandCursor; onClicked: search.text = "" }
            }
        }

        // One page per line in the sidebar; chips that wrap onto more lines in the compact header.
        Flow {
            id: nav
            x: 14
            y: searchBox.y + searchBox.height + (win.compact ? 8 : 14)
            width: sidebar.width - 28
            spacing: win.compact ? 6 : 2
            Repeater {
                id: navRepeater
                model: backend.pages
                delegate: Rectangle {
                    id: navItem
                    required property var modelData
                    required property int index
                    readonly property bool selected: !win.searching && win.pageId === navItem.modelData.id
                    width: win.compact ? Math.ceil(navText.implicitWidth) + 28 : nav.width
                    height: win.compact ? 32 : 36
                    radius: 8
                    color: navItem.selected ? win.ink : (navArea.containsMouse ? win.hover : "transparent")
                    activeFocusOnTab: true
                    Accessible.role: Accessible.PageTab
                    Accessible.name: navItem.modelData.title
                    Accessible.selected: navItem.selected

                    function choose() { search.text = ""; win.pageId = navItem.modelData.id; }
                    function go(step) {
                        var next = navRepeater.itemAt(navItem.index + step);
                        if (next) { next.choose(); next.forceActiveFocus(); }
                    }

                    Text {
                        id: navText
                        x: win.compact ? 14 : 12
                        anchors.verticalCenter: parent.verticalCenter
                        text: navItem.modelData.title
                        color: navItem.selected ? win.paper : win.ink
                        font.pixelSize: 14
                        font.weight: navItem.selected ? Font.DemiBold : Font.Normal
                    }
                    MouseArea {
                        id: navArea
                        anchors.fill: parent
                        hoverEnabled: true
                        cursorShape: Qt.PointingHandCursor
                        onClicked: navItem.choose()
                    }
                    Keys.onReturnPressed: navItem.choose()
                    Keys.onEnterPressed: navItem.choose()
                    Keys.onSpacePressed: navItem.choose()
                    Keys.onDownPressed: navItem.go(1)
                    Keys.onUpPressed: navItem.go(-1)
                    Keys.onRightPressed: navItem.go(1)
                    Keys.onLeftPressed: navItem.go(-1)
                    Rectangle {
                        anchors.fill: parent
                        anchors.margins: -3
                        radius: 11
                        color: "transparent"
                        border.width: 2
                        border.color: win.ink
                        visible: navItem.activeFocus
                    }
                }
            }
        }

        Text {
            visible: !win.compact   // in the header strip the "已保存" pill says the same
            x: 20
            anchors.bottom: parent.bottom
            anchors.bottomMargin: 18
            width: sidebar.width - 40
            text: "改动立即生效，无需保存"
            color: win.mute
            font.pixelSize: 12
            wrapMode: Text.Wrap
        }
    }

    // ---- content: a page header, then its groups of rows ----
    Item {
        id: pane
        x: win.compact ? 0 : win.sideWidth
        y: win.compact ? sidebar.height : 0
        width: win.paneWidth
        height: win.height - pane.y

        // the page's own paper: a snapshot of the content item does not include the window colour
        Rectangle { anchors.fill: parent; color: win.paper }

        Flickable {
            id: flick
            objectName: "pageFlick"   // the snapshot scrolls it
            anchors.fill: parent
            contentWidth: width
            contentHeight: (win.compact ? 22 : 32) + col.implicitHeight + 56
            clip: true
            boundsBehavior: Flickable.StopAtBounds
            flickableDirection: Flickable.VerticalFlick
            WheelBoost { flickable: flick }

            Item {
                id: pageBox
                property real shift: 0
                x: (flick.width - pageBox.width) / 2
                y: (win.compact ? 22 : 32) + pageBox.shift
                width: win.pageWidth
                height: col.implicitHeight

                ParallelAnimation {
                    id: enter
                    NumberAnimation { target: pageBox; property: "opacity"; from: 0; to: 1; duration: 200; easing.type: Easing.OutCubic }
                    NumberAnimation { target: pageBox; property: "shift"; from: 10; to: 0; duration: 220; easing.type: Easing.OutCubic }
                }

                Column {
                    id: col
                    width: parent.width
                    spacing: 22

                    Column {
                        id: head
                        width: col.width
                        spacing: 4
                        Text {
                            width: head.width
                            text: win.searching ? "搜索结果" : win.current.title
                            color: win.ink
                            font.pixelSize: 22
                            font.weight: Font.DemiBold
                        }
                        Text {
                            visible: text !== ""
                            width: head.width
                            text: win.searching ? "“" + win.query.trim() + "”" : win.current.summary
                            color: win.mute
                            font.pixelSize: 13
                            wrapMode: Text.Wrap
                        }
                    }

                    // The voice utterance lifecycle as a vertical timeline: stages and the hooks on them, top to bottom in the order one utterance passes them.
                    // Pick a position and its settings fill the pane beside it (under it on a narrow page); the hook switches are on the timeline itself.
                    Flow {
                        id: lifeBody
                        width: col.width
                        spacing: 24

                        Rectangle {
                            id: timeline
                            visible: win.lifeMode
                            width: win.splitLife ? win.timelineWidth : Math.min(lifeBody.width, 460)
                            height: tlCol.implicitHeight + 20
                            radius: 12
                            color: win.card
                            border.width: 1
                            border.color: win.line

                            Component {
                                id: viewRow
                                Rectangle {
                                    id: vRow
                                    required property var modelData
                                    readonly property bool chosen: win.lifecycleStage === vRow.modelData.id
                                    width: tlCol.width
                                    height: 36
                                    radius: 8
                                    color: vRow.chosen ? win.well : (vArea.containsMouse ? win.hover : "transparent")
                                    border.width: vRow.chosen ? 1.5 : 0
                                    border.color: win.ink
                                    Behavior on color { ColorAnimation { duration: 140; easing.type: Easing.OutCubic } }
                                    activeFocusOnTab: true
                                    Accessible.role: Accessible.PageTab
                                    Accessible.name: vRow.modelData.label
                                    Accessible.selected: vRow.chosen
                                    Text {
                                        x: 14
                                        anchors.verticalCenter: parent.verticalCenter
                                        text: vRow.modelData.label
                                        color: win.ink
                                        font.pixelSize: 13
                                        font.weight: vRow.chosen ? Font.DemiBold : Font.Medium
                                    }
                                    Text {
                                        anchors.right: parent.right
                                        anchors.rightMargin: 14
                                        anchors.verticalCenter: parent.verticalCenter
                                        text: vRow.modelData.hint
                                        color: win.mute
                                        font.pixelSize: 11
                                    }
                                    MouseArea { id: vArea; anchors.fill: parent; hoverEnabled: true; cursorShape: Qt.PointingHandCursor; onClicked: win.pick(vRow.modelData.id) }
                                    Keys.onReturnPressed: win.pick(vRow.modelData.id)
                                    Keys.onSpacePressed: win.pick(vRow.modelData.id)
                                    Rectangle { anchors.fill: parent; anchors.margins: -3; radius: 11; color: "transparent"; border.width: 2; border.color: win.ink; visible: vRow.activeFocus }
                                }
                            }

                            Column {
                                id: tlCol
                                x: 8
                                y: 10
                                width: timeline.width - 16
                                spacing: 0

                                Repeater { model: [{ id: "overview", label: "全部设置", hint: "一屏看完" }]; delegate: viewRow }

                                Repeater {
                                    id: nodeRepeater
                                    model: (win.lifecycleMeta && win.lifecycleMeta.nodes) || []
                                    delegate: Item {
                                        id: nd
                                        required property var modelData
                                        required property int index
                                        readonly property bool isStage: nd.modelData.kind === "stage"
                                        readonly property bool isBoundary: nd.modelData.kind === "boundary"
                                        readonly property bool isTap: nd.modelData.kind === "tap"
                                        readonly property var stageMeta: nd.isStage ? win.stageById(nd.modelData.id) : null
                                        readonly property string label: nd.isStage ? nd.stageMeta.name : nd.modelData.name
                                        readonly property string sub: nd.isStage ? nd.stageMeta.eng : nd.modelData.sub
                                        readonly property bool frontend: (nd.isStage ? nd.stageMeta.side : nd.modelData.side) === "frontend"
                                        readonly property bool chosen: win.lifecycleStage === nd.modelData.id
                                        readonly property var toggle: nd.modelData.toggle || null
                                        readonly property bool on: win.toggleOn(nd.toggle)
                                        readonly property bool resourceMissing: !!nd.modelData.resource && !win.hookConfigured(nd.modelData.resource)
                                        readonly property real spineX: 22
                                        readonly property real centerY: nd.isBoundary ? 30 : nd.height / 2
                                        readonly property real textX: nd.isTap ? 56 : 44
                                        width: tlCol.width
                                        height: nd.isBoundary ? 60 : (nd.isStage ? 48 : 42)
                                        activeFocusOnTab: !nd.isBoundary
                                        Accessible.role: nd.isBoundary ? Accessible.StaticText : Accessible.PageTab
                                        Accessible.name: nd.label + "，" + nd.sub
                                        Accessible.selected: nd.chosen

                                        function step(delta) {
                                            var i = nd.index + delta;
                                            while (i >= 0 && i < nodeRepeater.count) {
                                                var it = nodeRepeater.itemAt(i);
                                                if (it && !it.isBoundary) { win.pick(it.modelData.id); it.forceActiveFocus(); return; }
                                                i += delta;
                                            }
                                        }

                                        // the line the utterance travels along
                                        Rectangle {
                                            x: nd.spineX - 1
                                            y: nd.index === 0 ? nd.centerY : 0
                                            width: 2
                                            height: (nd.index === nodeRepeater.count - 1 ? nd.centerY : nd.height) - y
                                            color: win.faint
                                        }

                                        // a stage or hook row
                                        Rectangle {
                                            visible: !nd.isBoundary
                                            anchors.fill: parent
                                            anchors.topMargin: 2
                                            anchors.bottomMargin: 2
                                            radius: 8
                                            color: nd.chosen ? win.well : (rowArea.containsMouse ? win.hover : "transparent")
                                            border.width: nd.chosen ? 1.5 : 0
                                            border.color: win.ink
                                            Behavior on color { ColorAnimation { duration: 140; easing.type: Easing.OutCubic } }
                                        }
                                        MouseArea {
                                            id: rowArea
                                            visible: !nd.isBoundary
                                            anchors.fill: parent
                                            hoverEnabled: true
                                            cursorShape: Qt.PointingHandCursor
                                            onClicked: win.pick(nd.modelData.id)
                                        }
                                        // marker: a ring for a Gateway stage, a filled dot for a frontend one; a square for a hook on the line; a branch off the line for a tap
                                        Rectangle {
                                            visible: nd.isStage
                                            x: nd.spineX - 8; y: nd.centerY - 8; width: 16; height: 16; radius: 8
                                            color: nd.frontend ? win.ink : win.card
                                            border.width: 2; border.color: win.ink
                                            scale: nd.chosen ? 1.18 : 1
                                            Behavior on scale { NumberAnimation { duration: 180; easing.type: Easing.OutBack } }
                                        }
                                        Rectangle {
                                            visible: !nd.isStage && !nd.isBoundary && !nd.isTap
                                            x: nd.spineX - 6; y: nd.centerY - 6; width: 12; height: 12; radius: 3
                                            color: (!nd.toggle || nd.on) ? win.ink : win.card
                                            border.width: 2; border.color: win.ink
                                            scale: nd.chosen ? 1.18 : 1
                                            Behavior on scale { NumberAnimation { duration: 180; easing.type: Easing.OutBack } }
                                        }
                                        Rectangle {
                                            visible: nd.isTap
                                            x: nd.spineX; y: nd.centerY - 0.75; width: 18; height: 1.5
                                            color: nd.chosen ? win.ink : win.mute
                                            Behavior on color { ColorAnimation { duration: 140; easing.type: Easing.OutCubic } }
                                        }
                                        Rectangle {
                                            visible: nd.isTap
                                            x: nd.spineX + 18; y: nd.centerY - 4.5; width: 9; height: 9; radius: 4.5
                                            color: nd.on ? win.ink : win.card
                                            border.width: 1.5; border.color: nd.chosen ? win.ink : win.mute
                                            scale: nd.chosen ? 1.18 : 1
                                            Behavior on scale { NumberAnimation { duration: 180; easing.type: Easing.OutBack } }
                                        }
                                        Column {
                                            visible: !nd.isBoundary
                                            x: nd.textX
                                            anchors.verticalCenter: parent.verticalCenter
                                            width: nd.width - nd.textX - (nd.toggle ? 56 : 12)
                                            spacing: 1
                                            Text {
                                                width: parent.width
                                                text: nd.label
                                                color: win.ink
                                                font.pixelSize: nd.isStage ? 14 : 13
                                                font.weight: (nd.isStage || nd.chosen) ? Font.DemiBold : Font.Medium
                                                elide: Text.ElideRight
                                            }
                                            Text {
                                                width: parent.width
                                                text: nd.sub
                                                color: win.mute
                                                font.pixelSize: 11
                                                elide: Text.ElideRight
                                            }
                                        }
                                        // the switch of a hook, where the hook sits on the timeline
                                        Item {
                                            id: tTrack
                                            readonly property bool voided: !!nd.toggle && win.masterOff(nd.toggle.requires)
                                            visible: !!nd.toggle
                                            x: nd.width - 12 - width
                                            y: nd.centerY - height / 2
                                            width: 36
                                            height: 20
                                            opacity: tTrack.voided || (nd.resourceMissing && !nd.on) ? 0.45 : 1
                                            enabled: !tTrack.voided
                                            activeFocusOnTab: !tTrack.voided
                                            Accessible.role: Accessible.CheckBox
                                            Accessible.name: nd.label + "开关" + (nd.resourceMissing ? "（底层未配置）" : "")
                                            Accessible.checked: nd.on
                                            Keys.onSpacePressed: win.toggleFlip(nd.toggle)
                                            Keys.onReturnPressed: win.toggleFlip(nd.toggle)
                                            Rectangle {
                                                anchors.fill: parent
                                                radius: 10
                                                color: nd.on ? win.ink : "transparent"
                                                border.width: 1.5
                                                border.color: nd.on ? win.ink : win.faint
                                                Behavior on color { ColorAnimation { duration: 140 } }
                                            }
                                            Rectangle {
                                                y: 4
                                                x: nd.on ? 20 : 4
                                                width: 12; height: 12; radius: 6
                                                color: nd.on ? win.card : win.faint
                                                Behavior on x { NumberAnimation { duration: 140; easing.type: Easing.OutCubic } }
                                            }
                                            MouseArea {
                                                anchors.fill: parent
                                                anchors.margins: -6
                                                cursorShape: nd.resourceMissing && !nd.on ? Qt.ForbiddenCursor : Qt.PointingHandCursor
                                                onClicked: win.toggleFlip(nd.toggle)
                                            }
                                            Rectangle { anchors.fill: parent; anchors.margins: -3; radius: 13; color: "transparent"; border.width: 2; border.color: win.ink; visible: tTrack.activeFocus }
                                        }
                                        // where SpeechFinal leaves the Gateway: nothing above it can be undone by a cancel
                                        Item {
                                            visible: nd.isBoundary
                                            anchors.fill: parent
                                            Text { x: 44; y: 5; text: "Gateway"; color: win.mute; font.pixelSize: 10 }
                                            Rectangle { x: 4; y: 29; width: parent.width - 8; height: 1.5; color: win.ink }
                                            Rectangle {
                                                x: 40
                                                y: 19
                                                width: bText.implicitWidth + 16
                                                height: 22
                                                radius: 11
                                                color: win.card
                                                border.width: 1.5
                                                border.color: win.ink
                                                Text { id: bText; anchors.centerIn: parent; text: nd.label + " · " + nd.sub; color: win.ink; font.pixelSize: 11; font.weight: Font.DemiBold }
                                            }
                                            Text { x: 44; y: 44; text: "前端"; color: win.mute; font.pixelSize: 10 }
                                        }
                                        Keys.onReturnPressed: win.pick(nd.modelData.id)
                                        Keys.onSpacePressed: win.pick(nd.modelData.id)
                                        Keys.onDownPressed: nd.step(1)
                                        Keys.onUpPressed: nd.step(-1)
                                        Rectangle {
                                            visible: nd.activeFocus && !nd.isBoundary
                                            anchors.fill: parent
                                            anchors.margins: -1
                                            radius: 10
                                            color: "transparent"
                                            border.width: 2
                                            border.color: win.ink
                                        }
                                    }
                                }

                                Rectangle { visible: !!(win.lifecycleMeta && win.lifecycleMeta.appearance); width: tlCol.width; height: visible ? 1 : 0; color: win.line }
                                Repeater { model: (win.lifecycleMeta && win.lifecycleMeta.appearance) ? [{ id: "appearance", label: win.lifecycleMeta.appearance.label, hint: win.lifecycleMeta.appearance.hint }] : []; delegate: viewRow }
                            }

                            // Click feedback overlay: a vertical pulse travels top-to-bottom along the spine (sibling of tlCol so it never shifts layout).
                            Item {
                                id: pulseOverlay
                                visible: win.lifeMode && (win.lifecyclePulseOpacity > 0.01 || win.lifecyclePulseArrival > 0.01)
                                x: tlCol.x
                                y: tlCol.y
                                width: tlCol.width
                                height: tlCol.height
                                z: 2
                                readonly property real spineX: 22
                                readonly property real span: Math.max(0, win.lifecyclePulseEndY - win.lifecyclePulseStartY)
                                readonly property real headY: win.lifecyclePulseStartY + span * win.lifecyclePulseProgress

                                Rectangle {
                                    visible: pulseOverlay.span > 1
                                    x: pulseOverlay.spineX - 1.5
                                    y: win.lifecyclePulseStartY
                                    width: 3
                                    height: pulseOverlay.span * win.lifecyclePulseProgress
                                    radius: 1.5
                                    color: win.ink
                                    opacity: win.lifecyclePulseOpacity * 0.45
                                }
                                Rectangle {
                                    visible: pulseOverlay.span > 1
                                    x: pulseOverlay.spineX - 2.5
                                    y: Math.max(win.lifecyclePulseStartY, pulseOverlay.headY - 26)
                                    width: 5
                                    height: Math.min(26, pulseOverlay.headY - win.lifecyclePulseStartY)
                                    radius: 2.5
                                    color: win.ink
                                    opacity: win.lifecyclePulseOpacity * 0.92
                                }
                                Rectangle {
                                    x: pulseOverlay.spineX - 5
                                    y: pulseOverlay.headY - 5
                                    width: 10
                                    height: 10
                                    radius: 5
                                    color: win.ink
                                    opacity: win.lifecyclePulseOpacity
                                    scale: 0.9 + 0.3 * win.lifecyclePulseProgress
                                }
                                Rectangle {
                                    x: pulseOverlay.spineX - 12
                                    y: win.lifecyclePulseEndY - 12
                                    width: 24
                                    height: 24
                                    radius: 12
                                    color: "transparent"
                                    border.width: 2
                                    border.color: win.ink
                                    opacity: win.lifecyclePulseArrival * 0.65
                                    scale: 0.45 + 0.75 * (1 - win.lifecyclePulseArrival)
                                }
                            }
                        }

                        Column {
                            id: detail
                            width: (win.lifeMode && win.splitLife) ? lifeBody.width - win.timelineWidth - lifeBody.spacing : lifeBody.width
                            spacing: 22
                            opacity: win.detailOpacity
                            transform: Translate { y: win.detailOffsetY }

                            // what the picked position is, and where it can end
                            Column {
                                visible: win.lifeMode && !!win.activeHead
                                width: detail.width
                                spacing: 4
                                Text { width: parent.width; text: win.activeHead ? win.activeHead.title : ""; color: win.ink; font.pixelSize: 18; font.weight: Font.DemiBold; wrapMode: Text.Wrap }
                                Text { width: parent.width; text: win.activeHead ? win.activeHead.line : ""; color: win.mute; font.pixelSize: 12; wrapMode: Text.Wrap }
                                Text { width: parent.width; topPadding: 4; text: win.activeHead ? win.activeHead.summary : ""; color: win.ink; font.pixelSize: 13; wrapMode: Text.Wrap }
                                Text {
                                    visible: !!win.activeHead && win.activeHead.skipTo.length > 0
                                    width: parent.width
                                    text: win.activeHead ? "可以直接跳到：" + win.skipNames(win.activeHead.skipTo) : ""
                                    color: win.mute
                                    font.pixelSize: 12
                                    wrapMode: Text.Wrap
                                }
                                Text {
                                    visible: !!win.activeHead && win.activeHead.outcomes.length > 0
                                    width: parent.width
                                    text: {
                                        if (!win.activeHead) return "";
                                        var names = [];
                                        for (var i = 0; i < win.activeHead.outcomes.length; i++) names.push(win.outcomeName(win.activeHead.outcomes[i]));
                                        return "在这里可能的结局：" + names.join("、");
                                    }
                                    color: win.mute
                                    font.pixelSize: 12
                                    wrapMode: Text.Wrap
                                }
                            }

                            // the overview also lists the ways an utterance can end and the shortcuts through the stages
                            Column {
                                visible: win.lifeMode && win.lifecycleStage === "overview"
                                width: detail.width
                                spacing: 8
                            // Skip paths (real transitions from lifecycle.rs) — clean wrapped flow chips instead of breaking a phrase mid-word; a lifecycle without shortcuts (pinyin) lists none
                            Flow {
                                visible: !!win.lifecycleMeta && !!win.lifecycleMeta.skipPaths && win.lifecycleMeta.skipPaths.length > 0
                                width: detail.width
                                spacing: 6
                                Text {
                                    height: 18
                                    verticalAlignment: Text.AlignVCenter
                                    text: "跳过路径："
                                    color: win.mute
                                    font.pixelSize: 11
                                    font.weight: Font.DemiBold
                                }
                                Repeater {
                                    model: (win.lifecycleMeta && win.lifecycleMeta.skipPaths) || []
                                    delegate: Text {
                                        required property string modelData
                                        height: 18
                                        verticalAlignment: Text.AlignVCenter
                                        text: modelData
                                        color: win.mute
                                        font.pixelSize: 11
                                    }
                                }
                            }
                            // Terminal outcomes strip (marks any outcome the metadata calls unreached)
                            Flow {
                                width: detail.width
                                spacing: 6
                                Text {
                                    height: 20
                                    verticalAlignment: Text.AlignVCenter
                                    text: "终态："
                                    color: win.mute
                                    font.pixelSize: 11
                                    font.weight: Font.DemiBold
                                }
                                Repeater {
                                    model: (win.lifecycleMeta && win.lifecycleMeta.outcomes) || []
                                    delegate: Rectangle {
                                        required property var modelData
                                        height: 22
                                        width: Math.ceil(outTxt.implicitWidth) + 20
                                        radius: 11
                                        color: modelData.unreached ? "transparent" : win.well
                                        border.width: 1
                                        border.color: win.line
                                        Text {
                                            id: outTxt
                                            anchors.centerIn: parent
                                            text: modelData.unreached ? (modelData.name + " · 未接通") : (modelData.name + win.outcomeCount(modelData.id))
                                            color: modelData.unreached ? win.mute : win.ink
                                            font.pixelSize: 11
                                        }
                                    }
                                }
                            }
                            }


                    // one block per group: its title, then a card of rows split by hairlines
                    // (one column on a narrow window, two side by side on a wide one: see win.columns and win.splitGroups)
                    Row {
                      id: groupGrid
                      width: detail.width
                      spacing: win.columnGap
                      Repeater {
                        model: win.shownColumns
                        delegate: Column {
                          id: gcol
                          required property var modelData
                          width: (groupGrid.width - (win.columns - 1) * win.columnGap) / win.columns
                          spacing: 22
                          Repeater {
                        model: gcol.modelData
                        delegate: Column {
                            id: group
                            required property var modelData
                            width: gcol.width
                            spacing: 8

                            Text {
                                // beside the timeline the pane's head already names the position: a single group needs no second title
                                visible: group.modelData.title !== "" && !(win.lifeMode && !!win.activeHead && win.shown.length === 1)
                                text: group.modelData.title
                                color: win.mute
                                font.pixelSize: 13
                                font.weight: Font.DemiBold
                            }
                            // a group may explain itself under its title (the speech engine switches do)
                            Text {
                                visible: !!group.modelData.note
                                width: group.width
                                text: group.modelData.note || ""
                                color: win.mute
                                font.pixelSize: 13
                                wrapMode: Text.Wrap
                            }
                            Rectangle {
                                width: group.width
                                height: rows.implicitHeight
                                radius: 12
                                color: win.card
                                border.width: 1
                                border.color: win.line
                                Column {
                                    id: rows
                                    width: parent.width
                                    spacing: 0
                                    Repeater {
                                        model: group.modelData.entries
                                        delegate: Column {
                                            id: rowBox
                                            required property var modelData
                                            required property int index
                                            width: rows.width
                                            spacing: 0
                                            Rectangle {
                                                visible: rowBox.index > 0
                                                x: 18
                                                width: rowBox.width - 36
                                                height: 1
                                                color: win.line
                                            }
                                            // said once, above the first of the rows a switched-off master voids
                                            Text {
                                                visible: win.gated(rowBox.modelData) && !(rowBox.index > 0 && win.gated(group.modelData.entries[rowBox.index - 1]))
                                                x: 18
                                                width: rowBox.width - 36
                                                topPadding: 10
                                                text: visible ? "「" + rowBox.modelData.requires.label + "」已关闭，下面的设置不生效，打开后才能修改。" : ""
                                                color: win.mute
                                                font.pixelSize: 12
                                                wrapMode: Text.Wrap
                                            }
                                            Loader {
                                                enabled: !win.gated(rowBox.modelData)
                                                opacity: enabled ? 1 : 0.45
                                                property var entryData: rowBox.modelData
                                                width: rowBox.width
                                                height: item ? item.implicitHeight : 0
                                                sourceComponent: rowBox.modelData.control === "choice" ? choiceRow
                                                                 : rowBox.modelData.control === "switch" ? switchRow
                                                                 : rowBox.modelData.control === "text" ? textRow
                                                                 : rowBox.modelData.control === "screens" ? screensRow
                                                                 : rowBox.modelData.control === "themes" ? themeRow
                                                                 : rowBox.modelData.control === "profiles" ? profileRow
                                                                 : rowBox.modelData.control === "list" ? listRow
                                                                 : rowBox.modelData.control === "gallery" ? galleryRow
                                                                 : rowBox.modelData.control === "themeStore" ? themeStoreRow
                                                                 : rowBox.modelData.control === "deployment" ? deploymentRow
                                                                 : rowBox.modelData.control === "devices" ? devicesRow
                                                                 : rowBox.modelData.control === "keys" ? keysRow
                                                                 : rowBox.modelData.control === "shortcut" ? shortcutRow : infoRow
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                        }     // gcol
                      }       // outer Repeater (columns)
                    }         // groupGrid
                        }
                    }
                    // nothing matched the search
                    Column {
                        visible: win.searching && win.shown.length === 0
                        width: col.width
                        spacing: 4
                        Text { text: "没有找到相关的设置"; color: win.ink; font.pixelSize: 15 }
                        Text {
                            width: parent.width
                            text: "换个词试试，例如 屏幕、大小、工具栏，或 screen、size、toolbar。"
                            color: win.mute
                            font.pixelSize: 13
                            wrapMode: Text.Wrap
                        }
                    }

                }
            }
        }

        Rectangle {   // scroll position, only when the page is taller than the window
            visible: flick.contentHeight > flick.height + 1
            anchors.right: parent.right
            anchors.rightMargin: 3
            y: flick.visibleArea.yPosition * flick.height
            width: 4
            height: Math.max(24, flick.visibleArea.heightRatio * flick.height)
            radius: 2
            color: win.line
        }

                // "已保存" (Saved) shows for a moment after a change; a failed save stays until the next one works
        Rectangle {
            id: status
            readonly property bool failed: backend.failed
            anchors.right: parent.right
            anchors.bottom: parent.bottom
            anchors.margins: 18
            height: 34
            width: statusRow.width + 28
            radius: 17
            color: win.ink
            opacity: (win.flash || status.failed) ? 1 : 0
            visible: opacity > 0
            Behavior on opacity { NumberAnimation { duration: 160; easing.type: Easing.OutCubic } }
            Accessible.role: Accessible.AlertMessage
            Accessible.name: status.failed ? backend.notice : "已保存"
            Row {
                id: statusRow
                anchors.centerIn: parent
                spacing: 8
                Rectangle { width: 8; height: 8; radius: 4; anchors.verticalCenter: parent.verticalCenter; color: status.failed ? win.live : win.good }
                Text { text: status.failed ? backend.notice : "已保存"; color: win.paper; font.pixelSize: 13 }
            }
        }
    }

    // ---- rows. A row's entry comes from its Loader (parent.entryData), so nothing reads it before it exists. ----

    // A few named values as a sliding segmented control; an entry may ask for a live preview under it.
    Component {
        id: choiceRow
        Item {
            id: ch
            readonly property var entry: parent.entryData
            readonly property int idx: {
                var cs = ch.entry.choices;
                for (var i = 0; i < cs.length; i++)
                    if (cs[i].value === backend.values[ch.entry.key]) return i;
                return 0;
            }
            readonly property bool overridden: backend.overrides[ch.entry.key] !== undefined
            // false when the value is not one of the choices: no segment is selected then
            readonly property bool matched: ch.entry.choices.some(function (c) { return c.value === backend.values[ch.entry.key]; })
            // The cells are as wide as the longest label needs (never narrower than 64), so a long label is never cut off.
            FontMetrics { id: fm; font.pixelSize: 14 }
            readonly property int labelMax: {
                var m = 0, cs = ch.entry.choices;
                for (var i = 0; i < cs.length; i++)
                    m = Math.max(m, Math.ceil(fm.advanceWidth(cs[i].label)));
                return m;
            }
            readonly property int natural: Math.max(64, ch.labelMax + 28)
            // With more than four choices, or when the control would take more than half the row, it does not fit beside the
            // text: it goes under it.
            readonly property bool wide: ch.entry.choices.length > 4 || ch.entry.choices.length * ch.natural + 8 > (parent.width - 36) * 0.5
            // the previews have three states; every choice row builds them (hidden ones too), so the index is kept in range
            readonly property int pidx: Math.min(ch.idx, 2)
            implicitHeight: body.implicitHeight + 32

            Column {
                id: body
                x: 18
                y: 16
                width: parent.width - 36
                spacing: 14

                Item {
                    id: top
                    width: body.width
                    height: ch.wide ? tb.height + 12 + seg.height : Math.max(tb.height, seg.height)

                    Column {
                        id: tb
                        width: ch.wide ? top.width : top.width - seg.width - 16
                        spacing: 3
                        Text { width: tb.width; text: ch.entry.label; color: win.ink; font.pixelSize: 14; font.weight: Font.Medium }
                        Text { width: tb.width; text: ch.entry.desc; color: win.mute; font.pixelSize: 13; wrapMode: Text.Wrap }
                    }
                    Item {
                        id: seg
                        // under the text: as wide as the labels need but never wider than the row; beside it: the natural width
                        // more than five choices wrap into rows of five (the timbre list: two rows); fewer stay in one row
                        readonly property int cols: ch.entry.choices.length > 5 ? 5 : ch.entry.choices.length
                        readonly property int rows: Math.ceil(ch.entry.choices.length / seg.cols)
                        readonly property int cell: ch.entry.choices.length > 4
                            ? Math.max(Math.max(40, Math.min(seg.rows > 1 ? 72 : 52, Math.floor((body.width - 8) / seg.cols))), ch.labelMax + 16)
                            : Math.min(ch.natural, Math.floor((body.width - 8) / ch.entry.choices.length))
                        x: ch.wide ? 0 : top.width - seg.width
                        y: ch.wide ? tb.height + 12 : 0
                        width: seg.cols * seg.cell + 8
                        height: seg.rows * 28 + 8
                        activeFocusOnTab: true
                        Accessible.role: Accessible.RadioButton
                        Accessible.name: ch.entry.label
                        function step(d) {
                            var n = ch.idx + d, cs = ch.entry.choices;
                            if (n >= 0 && n < cs.length) backend.setValue(ch.entry.key, cs[n].value);
                        }
                        Keys.onLeftPressed: seg.step(-1)
                        Keys.onRightPressed: seg.step(1)
                        Keys.onUpPressed: if (seg.rows > 1) seg.step(-seg.cols)
                        Keys.onDownPressed: if (seg.rows > 1) seg.step(seg.cols)
                        Rectangle { anchors.fill: parent; radius: 10; color: win.paper; border.width: 1; border.color: win.line }
                        Rectangle {
                            x: 4 + (ch.idx % seg.cols) * seg.cell
                            y: 4 + Math.floor(ch.idx / seg.cols) * 28
                            width: seg.cell
                            height: 28
                            radius: 7
                            color: win.ink
                            visible: ch.matched
                            Behavior on x { NumberAnimation { duration: 180; easing.type: Easing.OutCubic } }
                            Behavior on y { NumberAnimation { duration: 180; easing.type: Easing.OutCubic } }
                        }
                        Grid {
                            x: 4
                            y: 4
                            columns: seg.cols
                            Repeater {
                                model: ch.entry.choices
                                delegate: Item {
                                    id: cell
                                    required property var modelData
                                    required property int index
                                    width: seg.cell
                                    height: 28
                                    Text {
                                        anchors.centerIn: parent
                                        width: Math.min(implicitWidth, parent.width - 4)
                                        horizontalAlignment: Text.AlignHCenter
                                        elide: Text.ElideRight
                                        text: cell.modelData.label
                                        color: ch.matched && ch.idx === cell.index ? win.paper : win.ink
                                        font.pixelSize: 14
                                        Behavior on color { ColorAnimation { duration: 140 } }
                                    }
                                    MouseArea {
                                        anchors.fill: parent
                                        cursorShape: Qt.PointingHandCursor
                                        onClicked: backend.setValue(ch.entry.key, cell.modelData.value)
                                    }
                                }
                            }
                        }
                        Rectangle {
                            anchors.fill: parent
                            anchors.margins: -3
                            radius: 13
                            color: "transparent"
                            border.width: 2
                            border.color: win.ink
                            visible: seg.activeFocus
                        }
                    }
                }

                Text {
                    visible: ch.overridden
                    width: body.width
                    text: "来自环境变量 " + ch.entry.env + "，当前生效：" + backend.overrides[ch.entry.key]
                    color: win.mute
                    font.pixelSize: 13
                    wrapMode: Text.Wrap
                }

                Text {
                    visible: !ch.matched
                    width: body.width
                    text: "文件里的值是 " + backend.values[ch.entry.key] + "，不在上面的选项中，目前按这个值生效；选择一项即可改用选项。"
                    color: win.mute
                    font.pixelSize: 13
                    wrapMode: Text.Wrap
                }

                // preview "voice-size": the panel at the chosen size, morphing as the choice changes
                Rectangle {
                    id: stage
                    visible: ch.entry.preview === "voice-size"
                    readonly property var dims: [{ w: 230, h: 34 }, { w: 300, h: 104 }, { w: 340, h: 132 }, { w: 460, h: 132 }]
                    readonly property string sample: "今天下午三点开会，记得把设置面板的设计稿发给我，另外帮我订一张明天去上海的高铁票，最好是早上九点以前到，再提醒我带上身份证和笔记本电脑的充电器，晚上回来之前别忘了取快递。"
                    width: body.width
                    height: 172
                    radius: 8
                    color: win.well
                    clip: true
                    Accessible.role: Accessible.StaticText
                    Accessible.name: "语音面板预览"

                    Rectangle {
                        id: pill
                        anchors.horizontalCenter: parent.horizontalCenter
                        anchors.bottom: parent.bottom
                        anchors.bottomMargin: 18
                        width: Math.min(stage.dims[ch.pidx].w, stage.width - 24)
                        height: stage.dims[ch.pidx].h
                        radius: ch.pidx === 0 ? pill.height / 2 : 14
                        color: win.ink
                        Behavior on width { NumberAnimation { duration: 240; easing.type: Easing.OutCubic } }
                        Behavior on height { NumberAnimation { duration: 240; easing.type: Easing.OutCubic } }
                        Behavior on radius { NumberAnimation { duration: 240; easing.type: Easing.OutCubic } }

                        Rectangle { x: 14; y: 13; width: 8; height: 8; radius: 4; color: win.live }
                        Text { x: 28; y: 9; text: "识别中"; color: win.inkMute; font.pixelSize: 12 }
                        Text {
                            objectName: "previewSample"   // elided on purpose: it shows how the real voice panel cuts a long sentence (clipReport skips it)
                            x: ch.pidx === 0 ? 82 : 14
                            y: ch.pidx === 0 ? 8 : 38
                            width: pill.width - x - 14
                            text: stage.sample
                            color: win.paper
                            font.pixelSize: 13
                            lineHeight: 1.2
                            wrapMode: Text.Wrap
                            maximumLineCount: [1, 3, 6, 6][ch.pidx]
                            elide: ch.pidx === 0 ? Text.ElideLeft : Text.ElideRight
                            Behavior on x { NumberAnimation { duration: 240; easing.type: Easing.OutCubic } }
                            Behavior on y { NumberAnimation { duration: 240; easing.type: Easing.OutCubic } }
                        }
                    }
                    Text {
                        anchors.right: parent.right
                        anchors.top: parent.top
                        anchors.margins: 10
                        text: "示意"
                        color: win.mute
                        font.pixelSize: 12
                    }
                }

                // preview "voice-position": a miniature screen; the pill moves to its upper third, middle or lower third with the choice
                Rectangle {
                    id: posStage
                    visible: ch.entry.preview === "voice-position"
                    width: body.width
                    height: 172
                    radius: 8
                    color: win.well
                    clip: true
                    Accessible.role: Accessible.StaticText
                    Accessible.name: "语音面板位置预览"

                    Rectangle {
                        id: miniScreen
                        anchors.centerIn: parent
                        width: 180
                        height: 110
                        radius: 6
                        color: win.card
                        border.width: 1
                        border.color: win.line

                        Rectangle {
                            id: miniPill
                            width: 64
                            height: 14
                            radius: 7
                            color: win.ink
                            x: (miniScreen.width - width) / 2
                            // the pill's centre sits at the middle of the upper third, of the screen, and of the lower third
                            y: [miniScreen.height / 6, miniScreen.height / 2, miniScreen.height * 5 / 6][ch.pidx] - height / 2
                            Behavior on y { NumberAnimation { duration: 240; easing.type: Easing.OutCubic } }
                        }
                    }
                    Text {
                        anchors.right: parent.right
                        anchors.top: parent.top
                        anchors.margins: 10
                        text: "示意"
                        color: win.mute
                        font.pixelSize: 12
                    }
                }
            }
        }
    }

    // The candidate card's theme: one tile per theme, each showing its dark and light variant side by side (they come as a pair).
        // Custom themes (files in the config folder's themes directory, decision 0073) come after the built-in ones and carry a small "自定义" badge.
        // "跟随系统" (Follow system) has one variant, the system's own colours. The selected tile has a full border and a filled name; arrow keys move.
    Component {
        id: themeRow
        Item {
            id: th
            readonly property var entry: parent.entryData
            readonly property var items: th.entry.swatches || []
            readonly property int idx: {
                for (var i = 0; i < th.items.length; i++)
                    if (th.items[i].value === backend.values[th.entry.key]) return i;
                return 0;
            }
            implicitHeight: body.implicitHeight + 32

            Column {
                id: body
                x: 18
                y: 16
                width: parent.width - 36
                spacing: 14

                Column {
                    width: body.width
                    spacing: 3
                    Text { width: body.width; text: th.entry.label; color: win.ink; font.pixelSize: 14; font.weight: Font.Medium }
                    Text { width: body.width; text: th.entry.desc; color: win.mute; font.pixelSize: 13; wrapMode: Text.Wrap }
                }

                Item {
                    id: grid
                    width: body.width
                    height: flow.height
                    activeFocusOnTab: true
                    Accessible.role: Accessible.RadioButton
                    Accessible.name: th.entry.label
                    function step(d) {
                        var n = th.idx + d;
                        if (n >= 0 && n < th.items.length) backend.setValue(th.entry.key, th.items[n].value);
                    }
                    Keys.onLeftPressed: grid.step(-1)
                    Keys.onRightPressed: grid.step(1)

                    Flow {
                        id: flow
                        width: grid.width
                        spacing: 10
                        Repeater {
                            model: th.items
                            delegate: Rectangle {
                                id: tile
                                required property var modelData
                                required property int index
                                readonly property bool chosen: th.idx === tile.index
                                width: 146
                                height: 100
                                radius: 12
                                color: tileHit.containsMouse && !tile.chosen ? win.hover : win.paper
                                border.width: tile.chosen ? 2 : 1
                                border.color: tile.chosen ? win.ink : win.line
                                Accessible.role: Accessible.RadioButton
                                Accessible.name: tile.modelData.label + (tile.modelData.custom ? "，自定义主题" : "") + (tile.modelData.single ? "，深浅随系统" : "，深色和浅色成对")
                                Accessible.checked: tile.chosen

                                Row {
                                    x: (tile.width - width) / 2
                                    y: 10
                                    spacing: 6
                                    MiniCard { sw: tile.modelData.dark; width: tile.modelData.single ? 130 : 62; visible: true }
                                    MiniCard { sw: tile.modelData.light; visible: !tile.modelData.single }
                                }
                                Rectangle {
                                    x: (tile.width - width) / 2
                                    y: 70
                                    width: Math.min(Math.max(nameText.implicitWidth + 20, 56), tile.width - 10)
                                    height: 22
                                    radius: 11
                                    color: tile.chosen ? win.ink : "transparent"
                                    Behavior on color { ColorAnimation { duration: 140 } }
                                    Text {
                                        id: nameText
                                        anchors.centerIn: parent
                                        width: Math.min(implicitWidth, tile.width - 30)
                                        elide: Text.ElideRight
                                        text: tile.modelData.label
                                        color: tile.chosen ? win.paper : win.ink
                                        font.pixelSize: 13
                                        font.weight: tile.chosen ? Font.Medium : Font.Normal
                                    }
                                }
                                Rectangle {
                                    visible: !!tile.modelData.custom
                                    x: tile.width - width - 6
                                    y: 4
                                    width: customText.implicitWidth + 10
                                    height: 16
                                    radius: 8
                                    color: win.paper
                                    border.width: 1
                                    border.color: win.line
                                    Text { id: customText; anchors.centerIn: parent; text: "自定义"; color: win.mute; font.pixelSize: 10 }
                                }
                                MouseArea {
                                    id: tileHit
                                    anchors.fill: parent
                                    hoverEnabled: true
                                    cursorShape: Qt.PointingHandCursor
                                    onClicked: { grid.forceActiveFocus(); backend.setValue(th.entry.key, tile.modelData.value) }
                                }
                                Rectangle {
                                    anchors.fill: parent
                                    anchors.margins: -4
                                    radius: 16
                                    color: "transparent"
                                    border.width: 2
                                    border.color: win.ink
                                    visible: grid.activeFocus && tile.chosen
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // Built-in pinyin engine profiles: one card per profile (its engines, the measured numbers, what is missing); a click writes the
    // whole engine list. The numbers come from the fusion experiment (profiles.rs), the link opens the docs in the system language.
    Component {
        id: profileRow
        Item {
            id: pf
            readonly property var entry: parent.entryData
            readonly property var cards: (pf.entry.extra && pf.entry.extra.profiles) || []
            readonly property string current: backend.values[pf.entry.key] || "custom"
            readonly property bool overridden: backend.overrides[pf.entry.key] !== undefined
            readonly property bool gatewayUnknown: pf.cards.length > 0 && pf.cards[0].status === "unknown"
            readonly property string docsUrl: pf.entry.extra && pf.entry.extra.docs
                ? (Qt.locale().name.indexOf("zh") === 0 ? pf.entry.extra.docs.zh : pf.entry.extra.docs.en) : ""
            implicitHeight: body.implicitHeight + 32

            Column {
                id: body
                x: 18
                y: 16
                width: parent.width - 36
                spacing: 12

                Column {
                    width: body.width
                    spacing: 3
                    Text { width: body.width; text: pf.entry.label; color: win.ink; font.pixelSize: 14; font.weight: Font.Medium }
                    Text { width: body.width; text: pf.entry.desc; color: win.mute; font.pixelSize: 13; wrapMode: Text.Wrap }
                    Text {
                        visible: pf.current === "custom" && !pf.overridden
                        width: body.width
                        text: "现在是自定义组合，没有哪个方案被选中。"
                        color: win.mute; font.pixelSize: 13; wrapMode: Text.Wrap
                    }
                    Text {
                        visible: pf.gatewayUnknown
                        width: body.width
                        text: "还没连上 Gateway，不能确认方案里的引擎是否都在。"
                        color: win.mute; font.pixelSize: 13; wrapMode: Text.Wrap
                    }
                    Text {
                        visible: pf.overridden
                        width: body.width
                        text: "来自环境变量 " + pf.entry.env + "，这里改不了；去掉环境变量后再选。"
                        color: win.mute; font.pixelSize: 13; wrapMode: Text.Wrap
                    }
                }

                Repeater {
                    model: pf.cards
                    delegate: Rectangle {
                        id: card
                        required property var modelData
                        readonly property bool chosen: pf.current === card.modelData.id
                        width: body.width
                        height: cardCol.implicitHeight + 24
                        radius: 12
                        opacity: pf.overridden && !card.chosen ? 0.55 : 1
                        color: cardHit.containsMouse && !card.chosen && !pf.overridden ? win.hover : win.paper
                        border.width: card.chosen ? 2 : 1
                        border.color: card.chosen ? win.ink : win.line
                        activeFocusOnTab: !pf.overridden
                        Accessible.role: Accessible.RadioButton
                        Accessible.name: card.modelData.name + (card.modelData.recommended ? "，推荐" : "") + "。" + card.modelData.summary
                        Accessible.checked: card.chosen
                        function choose() { if (!pf.overridden) backend.setValue(pf.entry.key, card.modelData.id); }
                        Keys.onReturnPressed: card.choose()
                        Keys.onSpacePressed: card.choose()

                        MouseArea {
                            id: cardHit
                            anchors.fill: parent
                            hoverEnabled: true
                            cursorShape: pf.overridden ? Qt.ArrowCursor : Qt.PointingHandCursor
                            onClicked: { card.forceActiveFocus(); card.choose() }
                        }
                        Column {
                            id: cardCol
                            x: 14
                            y: 12
                            width: card.width - 28
                            spacing: 7

                            Row {
                                spacing: 8
                                Text { text: card.modelData.name; color: win.ink; font.pixelSize: 14; font.weight: Font.DemiBold }
                                Rectangle {
                                    visible: card.modelData.recommended
                                    anchors.verticalCenter: parent.verticalCenter
                                    width: recText.implicitWidth + 14; height: 18; radius: 9
                                    color: win.ink
                                    Text { id: recText; anchors.centerIn: parent; text: "推荐"; color: win.paper; font.pixelSize: 12 }
                                }
                                Text {
                                    visible: card.chosen
                                    anchors.verticalCenter: parent.verticalCenter
                                    text: "使用中"; color: win.ink; font.pixelSize: 13; font.weight: Font.Medium
                                }
                            }
                            Text { width: cardCol.width; text: card.modelData.summary; color: win.mute; font.pixelSize: 13; wrapMode: Text.Wrap }

                            Flow {
                                width: cardCol.width
                                spacing: 6
                                Repeater {
                                    model: card.modelData.engines
                                    delegate: Rectangle {
                                        id: chip
                                        required property var modelData
                                        width: chipRow.implicitWidth + 18
                                        height: 24
                                        radius: 12
                                        color: "transparent"
                                        border.width: 1
                                        border.color: chip.modelData.missing ? win.mute : win.line
                                        Row {
                                            id: chipRow
                                            anchors.centerIn: parent
                                            spacing: 6
                                            Rectangle {
                                                anchors.verticalCenter: parent.verticalCenter
                                                width: 8; height: 8; radius: 4
                                                color: chip.modelData.missing ? "transparent" : chip.modelData.color
                                                border.width: 1
                                                border.color: chip.modelData.missing ? win.mute : Qt.alpha(win.ink, 0.3)
                                            }
                                            Text {
                                                text: chip.modelData.name + (chip.modelData.missing ? "（缺）" : "")
                                                color: chip.modelData.missing ? win.mute : win.ink
                                                font.pixelSize: 12
                                                font.strikeout: chip.modelData.missing
                                            }
                                        }
                                    }
                                }
                            }

                            Text {
                                width: cardCol.width
                                text: "首选 " + card.modelData.top1.toFixed(1) + "%　前三名加权 " + card.modelData.weighted.toFixed(1)
                                      + "%　首页 " + card.modelData.top5.toFixed(1) + "%\n最慢一路 " + card.modelData.p99.toFixed(card.modelData.p99 < 100 ? 1 : 0)
                                      + " 毫秒　外部桥接 " + card.modelData.bridges + " 路"
                                color: win.ink; font.pixelSize: 13; wrapMode: Text.Wrap
                            }
                            Text {
                                visible: card.modelData.overLimit
                                width: cardCol.width
                                text: "最慢一路超过线上 150 毫秒的限时，万象的一部分键会被丢掉，实际效果低于上面的数字。"
                                color: win.bad; font.pixelSize: 13; wrapMode: Text.Wrap
                            }
                            Text {
                                visible: card.modelData.status === "missing"
                                width: cardCol.width
                                text: card.modelData.noneAvailable
                                      ? "缺少：" + card.modelData.missing.join("、") + "。Gateway 里一路都没有，选了也不起作用，会用全部可用的后端；它们登记后自动参与。"
                                      : "缺少：" + card.modelData.missing.join("、") + "。Gateway 里没有这几路，可以先选，现在只用已有的；它们登记后自动参与。"
                                color: win.bad; font.pixelSize: 13; wrapMode: Text.Wrap
                            }
                        }
                        Rectangle {
                            anchors.fill: parent
                            anchors.margins: -4
                            radius: 16
                            color: "transparent"
                            border.width: 2
                            border.color: win.ink
                            visible: card.activeFocus
                        }
                    }
                }

                Text {
                    id: docsLink
                    visible: pf.docsUrl !== ""
                    text: "查看这些方案的说明和实验数据 ↗"
                    color: win.ink
                    font.pixelSize: 13
                    font.underline: true
                    activeFocusOnTab: true
                    Accessible.role: Accessible.Link
                    Accessible.name: "查看这些方案的说明和实验数据，在浏览器里打开"
                    Keys.onReturnPressed: Qt.openUrlExternally(pf.docsUrl)
                    Keys.onSpacePressed: Qt.openUrlExternally(pf.docsUrl)
                    MouseArea {
                        anchors.fill: parent
                        cursorShape: Qt.PointingHandCursor
                        onClicked: Qt.openUrlExternally(pf.docsUrl)
                    }
                    Rectangle {
                        anchors.fill: parent
                        anchors.margins: -3
                        radius: 4
                        color: "transparent"
                        border.width: 2
                        border.color: win.ink
                        visible: docsLink.activeFocus
                    }
                }
            }
        }
    }

    Component {
        id: textRow
        Item {
            id: field
            readonly property var entry: parent.entryData
            implicitHeight: fieldColumn.height + 32
            Column {
                id: fieldColumn
                x: 18
                y: 16
                width: parent.width - 36
                spacing: 6
                Text { text: field.entry.label; color: win.ink; font.pixelSize: 14; font.weight: Font.Medium }
                LineInput {
                    id: editor
                    width: parent.width
                    label: field.entry.label
                    secret: !!(field.entry.extra && field.entry.extra.secret)
                    hint: (field.entry.extra && field.entry.extra.placeholder) || ""
                    ink: win.ink; paper: win.paper; line: win.line; mute: win.mute
                    onEdited: backend.setValue(field.entry.key, text)
                    // Keep the cursor and spaces intact while the saved value is trimmed.
                    Binding {
                        target: editor
                        property: "text"
                        value: backend.values[field.entry.key] || ""
                        when: !editor.editing
                        restoreMode: Binding.RestoreNone
                    }
                }
                Text {
                    width: parent.width
                    color: win.mute
                    font.pixelSize: 13
                    wrapMode: Text.Wrap
                    textFormat: Text.PlainText
                    text: (field.entry.extra && field.entry.extra.preview && editor.text.trim()) ? "开启后示例：你好（" + editor.text.trim() + "）" : field.entry.desc
                }
            }
        }
    }

    // An on/off switch; the whole row is the target.
    Component {
        id: switchRow
        Item {
            id: tg
            readonly property var entry: parent.entryData
            readonly property bool on: backend.values[tg.entry.key] === "on"
            readonly property bool overridden: backend.overrides[tg.entry.key] !== undefined
            readonly property var hookMeta: (tg.entry.extra && tg.entry.extra.hook) ? tg.entry.extra : null
            readonly property bool resourceMissing: !!tg.hookMeta && !!tg.hookMeta.resource && !!backend.hooks && !!backend.hooks.known && !win.hookConfigured(tg.hookMeta.resource)
            readonly property string hookNote: win.hookStateNote(tg.entry)
            implicitHeight: trow.height + 32
            function flip() { backend.setValue(tg.entry.key, tg.on ? "off" : "on"); }

            MouseArea { anchors.fill: parent; cursorShape: tg.resourceMissing && !tg.on ? Qt.ForbiddenCursor : Qt.PointingHandCursor; onClicked: tg.flip() }
            Item {
                id: trow
                x: 18
                y: 16
                width: parent.width - 36
                height: Math.max(tcol.height, 26)
                Column {
                    id: tcol
                    width: trow.width - 60
                    spacing: 4
                    Row {
                        spacing: 8
                        Rectangle {
                            visible: !!tg.entry.color
                            anchors.verticalCenter: parent.verticalCenter
                            width: 9; height: 9; radius: 4.5
                            color: tg.entry.color || "transparent"
                            border.width: 1
                            border.color: Qt.alpha(win.ink, 0.3)
                        }
                        Text { text: tg.entry.label; color: win.ink; font.pixelSize: 14; font.weight: Font.Medium }
                    }
                    Flow {
                        visible: !!tg.hookMeta
                        width: tcol.width
                        spacing: 5
                        Rectangle {
                            height: 18; width: kText.implicitWidth + 12; radius: 9
                            color: win.well
                            Text { id: kText; anchors.centerIn: parent; text: tg.hookMeta ? (tg.hookMeta.kind === "tap" ? "Tap" : "Inline") : ""; color: win.ink; font.pixelSize: 10; font.weight: Font.DemiBold }
                        }
                        Rectangle {
                            height: 18; width: dText.implicitWidth + 12; radius: 9
                            color: win.paper; border.width: 1; border.color: win.line
                            Text { id: dText; anchors.centerIn: parent; text: tg.hookMeta ? ("时限 " + tg.hookMeta.deadline) : ""; color: win.mute; font.pixelSize: 10 }
                        }
                        Rectangle {
                            height: 18; width: eText.implicitWidth + 12; radius: 9
                            color: tg.hookMeta && tg.hookMeta.egress !== "本机" ? win.ink : win.paper
                            border.width: 1; border.color: tg.hookMeta && tg.hookMeta.egress !== "本机" ? win.ink : win.line
                            Text { id: eText; anchors.centerIn: parent; text: tg.hookMeta ? tg.hookMeta.egress : ""; color: tg.hookMeta && tg.hookMeta.egress !== "本机" ? win.paper : win.mute; font.pixelSize: 10 }
                        }
                        Rectangle {
                            visible: !!tg.hookMeta && !!tg.hookMeta.textKept
                            height: 18; width: tKeep.implicitWidth + 12; radius: 9
                            color: win.paper; border.width: 1; border.color: win.bad
                            Text { id: tKeep; anchors.centerIn: parent; text: "含识别文字"; color: win.bad; font.pixelSize: 10 }
                        }
                    }
                    Text { width: tcol.width; text: tg.entry.desc; color: win.mute; font.pixelSize: 13; wrapMode: Text.Wrap }
                    Text {
                        visible: tg.hookNote !== ""
                        width: tcol.width
                        text: tg.hookNote
                        color: tg.resourceMissing ? win.bad : win.mute
                        font.pixelSize: 12
                        wrapMode: Text.Wrap
                    }
                    Text {
                        visible: tg.overridden
                        width: tcol.width
                        text: "来自环境变量 " + tg.entry.env + "，当前生效：" + (tg.on ? "开" : "关")
                        color: win.mute
                        font.pixelSize: 13
                        wrapMode: Text.Wrap
                    }
                }
                Item {
                    id: track
                    x: trow.width - width
                    width: 44
                    height: 26
                    opacity: tg.resourceMissing && !tg.on ? 0.45 : 1
                    activeFocusOnTab: true
                    Accessible.role: Accessible.CheckBox
                    Accessible.name: tg.entry.label + (tg.resourceMissing ? "（底层未配置）" : "")
                    Accessible.checked: tg.on
                    Keys.onSpacePressed: tg.flip()
                    Keys.onReturnPressed: tg.flip()
                    Rectangle {
                        anchors.fill: parent
                        radius: 13
                        color: tg.on ? win.ink : "transparent"
                        border.width: 1.5
                        border.color: tg.on ? win.ink : win.faint
                        Behavior on color { ColorAnimation { duration: 140 } }
                    }
                    Rectangle {
                        id: knob
                        y: tg.on ? 3 : 6
                        x: tg.on ? 21 : 6
                        width: tg.on ? 20 : 14
                        height: width
                        radius: width / 2
                        color: tg.on ? win.card : win.faint
                        Behavior on x { NumberAnimation { duration: 140; easing.type: Easing.OutCubic } }
                        Behavior on y { NumberAnimation { duration: 140; easing.type: Easing.OutCubic } }
                        Behavior on width { NumberAnimation { duration: 140; easing.type: Easing.OutCubic } }
                    }
                    Rectangle {
                        anchors.fill: parent
                        anchors.margins: -3
                        radius: 16
                        color: "transparent"
                        border.width: 2
                        border.color: win.ink
                        visible: track.activeFocus
                    }
                }
            }
        }
    }

    // The screen order: a map of the connected screens laid out as they are; click a screen to add it to the order or take it out.
    Component {
        id: screensRow
        Item {
            id: sc
            readonly property var entry: parent.entryData
            readonly property bool locked: backend.overrides[sc.entry.key] !== undefined
            implicitHeight: sbody.implicitHeight + 32

            Column {
                id: sbody
                x: 18
                y: 16
                width: parent.width - 36
                spacing: 14

                Column {
                    width: sbody.width
                    spacing: 3
                    Text { width: sbody.width; text: sc.entry.label; color: win.ink; font.pixelSize: 14; font.weight: Font.Medium }
                    Text { width: sbody.width; text: sc.entry.desc; color: win.mute; font.pixelSize: 13; wrapMode: Text.Wrap }
                }

                Text {
                    visible: sc.locked
                    width: sbody.width
                    text: "来自环境变量 " + sc.entry.env + "，当前生效：" + backend.overrides[sc.entry.key] + "。取消这个环境变量后，才能在这里修改。"
                    color: win.mute
                    font.pixelSize: 13
                    wrapMode: Text.Wrap
                }

                Rectangle {
                    id: map
                    readonly property var box: {
                        var r = backend.screens;
                        if (r.length === 0) return { x: 0, y: 0, w: 1, h: 1 };
                        var x0 = 1e9, y0 = 1e9, x1 = -1e9, y1 = -1e9;
                        for (var i = 0; i < r.length; i++) {
                            x0 = Math.min(x0, r[i].x); y0 = Math.min(y0, r[i].y);
                            x1 = Math.max(x1, r[i].x + r[i].width); y1 = Math.max(y1, r[i].y + r[i].height);
                        }
                        return { x: x0, y: y0, w: x1 - x0, h: y1 - y0 };
                    }
                    readonly property real k: Math.min((map.width - 48) / map.box.w, (map.height - 48) / map.box.h, 0.2)
                    width: sbody.width
                    height: 176
                    radius: 8
                    color: win.well
                    clip: true
                    opacity: sc.locked ? 0.55 : 1

                    Text {
                        visible: backend.screens.length === 0
                        anchors.centerIn: parent
                        text: "没有检测到屏幕"
                        color: win.mute
                        font.pixelSize: 13
                    }

                    Repeater {
                        model: backend.screens
                        delegate: Rectangle {
                            id: tile
                            required property var modelData
                            readonly property bool picked: tile.modelData.rank > 0
                            x: (map.width - map.box.w * map.k) / 2 + (tile.modelData.x - map.box.x) * map.k + 1.5
                            y: (map.height - map.box.h * map.k) / 2 + (tile.modelData.y - map.box.y) * map.k + 1.5
                            width: tile.modelData.width * map.k - 3
                            height: tile.modelData.height * map.k - 3
                            radius: 6
                            color: tile.picked ? win.ink : win.card
                            border.width: 1
                            border.color: tile.picked ? win.ink : (tileArea.containsMouse ? win.ink : win.line)
                            clip: true
                            activeFocusOnTab: !sc.locked
                            Behavior on color { ColorAnimation { duration: 140 } }
                            Accessible.role: Accessible.CheckBox
                            Accessible.name: "屏幕 " + tile.modelData.name + "，" + tile.modelData.width + "×" + tile.modelData.height
                                             + (tile.picked ? "，第 " + tile.modelData.rank + " 优先" : "，未选择")
                            Accessible.checked: tile.picked
                            Keys.onSpacePressed: backend.toggleScreen(tile.modelData.number)
                            Keys.onReturnPressed: backend.toggleScreen(tile.modelData.number)

                            Column {
                                anchors.centerIn: parent
                                spacing: 2
                                Text {
                                    anchors.horizontalCenter: parent.horizontalCenter
                                    text: tile.modelData.name
                                    color: tile.picked ? win.paper : win.ink
                                    font.pixelSize: 13
                                    font.weight: Font.DemiBold
                                }
                                Text {
                                    anchors.horizontalCenter: parent.horizontalCenter
                                    text: tile.modelData.width + "×" + tile.modelData.height
                                    color: tile.picked ? win.inkMute : win.mute
                                    font.pixelSize: 12
                                }
                                Text {
                                    visible: tile.modelData.primary
                                    anchors.horizontalCenter: parent.horizontalCenter
                                    text: "主屏"
                                    color: tile.picked ? win.inkMute : win.mute
                                    font.pixelSize: 12
                                }
                            }
                            Rectangle {   // the screen's place in the order
                                visible: tile.picked
                                anchors.top: parent.top
                                anchors.right: parent.right
                                anchors.margins: 6
                                width: 22
                                height: 22
                                radius: 11
                                color: win.paper
                                Text { anchors.centerIn: parent; text: tile.modelData.rank; color: win.ink; font.pixelSize: 13; font.weight: Font.DemiBold }
                            }
                            MouseArea {
                                id: tileArea
                                anchors.fill: parent
                                enabled: !sc.locked
                                hoverEnabled: true
                                cursorShape: sc.locked ? Qt.ArrowCursor : Qt.PointingHandCursor
                                onClicked: backend.toggleScreen(tile.modelData.number)
                            }
                            Rectangle {
                                anchors.fill: parent
                                anchors.margins: -3
                                radius: 9
                                color: "transparent"
                                border.width: 2
                                border.color: win.ink
                                visible: tile.activeFocus
                            }
                        }
                    }
                }

                // the order as chips, each with a way out; entries that name no connected screen stay visible so they can be removed
                Flow {
                    width: sbody.width
                    spacing: 8
                    Text {
                        height: 28
                        verticalAlignment: Text.AlignVCenter
                        text: backend.screenOrder.length > 0 ? "优先顺序" : "未设置，由系统决定"
                        color: win.mute
                        font.pixelSize: 13
                    }
                    Repeater {
                        model: backend.screenOrder
                        delegate: Rectangle {
                            id: chip
                            required property var modelData
                            width: chipRow.width + 20
                            height: 28
                            radius: 14
                            color: win.paper
                            border.width: 1
                            border.color: win.line
                            opacity: chip.modelData.connected ? 1 : 0.8
                            Row {
                                id: chipRow
                                x: 10
                                anchors.verticalCenter: parent.verticalCenter
                                spacing: 6
                                Text { text: chip.modelData.index + 1; color: win.mute; font.pixelSize: 13; font.weight: Font.DemiBold }
                                Text {
                                    text: chip.modelData.label + (chip.modelData.connected ? "" : "（未连接）")
                                    color: win.ink
                                    font.pixelSize: 13
                                }
                                Item {
                                    width: 16
                                    height: 16
                                    anchors.verticalCenter: parent.verticalCenter
                                    visible: !sc.locked
                                    Accessible.role: Accessible.Button
                                    Accessible.name: "移出 " + chip.modelData.label
                                    Rectangle { anchors.centerIn: parent; width: 9; height: 1.5; rotation: 45; color: win.mute }
                                    Rectangle { anchors.centerIn: parent; width: 9; height: 1.5; rotation: -45; color: win.mute }
                                    MouseArea {
                                        anchors.fill: parent
                                        anchors.margins: -4
                                        cursorShape: Qt.PointingHandCursor
                                        onClicked: backend.removeScreenToken(chip.modelData.index)
                                    }
                                }
                            }
                        }
                    }
                    Item {
                        visible: backend.screenOrder.length > 0 && !sc.locked
                        width: resetText.width
                        height: 28
                        Accessible.role: Accessible.Button
                        Accessible.name: "恢复默认"
                        Text {
                            id: resetText
                            anchors.verticalCenter: parent.verticalCenter
                            text: "恢复默认"
                            color: win.ink
                            font.pixelSize: 13
                            font.underline: resetArea.containsMouse
                        }
                        MouseArea {
                            id: resetArea
                            anchors.fill: parent
                            hoverEnabled: true
                            cursorShape: Qt.PointingHandCursor
                            onClicked: backend.clearScreens()
                        }
                    }
                }
            }
        }
    }

    // How the Gateway and the Wanxiang backend run (decision 0076, src/deployment_panel.rs): the mode the install script recorded and one button that opens a
    // terminal running `pinshuo-install install --mode <other> --with-ui` (the bridge spawns it; sudo asks for the password there). The panel does not follow the run:
    // the row is reread each time the window opens. Without the install script's copy there is no button, only why, and the command stays selectable to copy.
    Component {
        id: devicesRow
        Item {
            id: dv
            readonly property var entry: parent.entryData
            readonly property var data_: JSON.parse(backend.values[dv.entry.key] || "{}")
            implicitHeight: dvBody.implicitHeight + 32

            Column {
                id: dvBody
                x: 18
                y: 16
                width: parent.width - 36
                spacing: 10

                Column {
                    width: dvBody.width
                    spacing: 3
                    Text { width: parent.width; text: dv.entry.label; color: win.ink; font.pixelSize: 14; font.weight: Font.Medium }
                    Text { width: parent.width; text: dv.entry.desc; color: win.mute; font.pixelSize: 13; wrapMode: Text.Wrap }
                }

                Column {
                    width: dvBody.width
                    spacing: 6
                    Repeater {
                        model: dv.data_.devices || []
                        delegate: Rectangle {
                            id: dev
                            required property var modelData
                            readonly property bool chosen: dv.data_.selected === dev.modelData.value
                            width: dvBody.width
                            height: names.implicitHeight + 16
                            radius: 10
                            color: win.paper
                            border.width: dev.chosen || dev.activeFocus ? 2 : 1
                            border.color: dev.chosen || dev.activeFocus ? win.ink : win.line
                            activeFocusOnTab: true
                            Accessible.role: Accessible.RadioButton
                            Accessible.name: dev.modelData.label
                            Accessible.checked: dev.chosen
                            function pick() { backend.setValue(dv.entry.key, dev.modelData.value); }
                            Keys.onSpacePressed: dev.pick()
                            Keys.onReturnPressed: dev.pick()

                            Rectangle {
                                x: 12
                                anchors.verticalCenter: parent.verticalCenter
                                width: 14
                                height: 14
                                radius: 7
                                color: "transparent"
                                border.width: 1
                                border.color: win.ink
                                Rectangle { anchors.centerIn: parent; width: 8; height: 8; radius: 4; color: win.ink; visible: dev.chosen }
                            }
                            Column {
                                id: names
                                x: 36
                                anchors.verticalCenter: parent.verticalCenter
                                width: parent.width - 48
                                spacing: 2
                                Text { width: parent.width; text: dev.modelData.label; color: win.ink; font.pixelSize: 14; wrapMode: Text.Wrap }
                                Text { width: parent.width; visible: text !== ""; text: dev.modelData.note; color: win.mute; font.pixelSize: 13; wrapMode: Text.Wrap }
                            }
                            MouseArea {
                                anchors.fill: parent
                                cursorShape: Qt.PointingHandCursor
                                onClicked: dev.pick()
                            }
                        }
                    }
                }
            }
        }
    }

    Component {
        id: deploymentRow
        Item {
            id: dp
            readonly property var entry: parent.entryData
            readonly property var st: backend.parse(backend.values[dp.entry.key], ({ available: false, reason: "", mode: "container", modeLabel: "容器", modeNote: "", target: "host", targetLabel: "宿主机服务", command: "", config: "", launched: "" }))
            readonly property bool launched: dp.st.launched !== ""
            implicitHeight: dbody.implicitHeight + 32

            Column {
                id: dbody
                x: 18
                y: 16
                width: parent.width - 36
                spacing: 12

                Column {
                    width: dbody.width
                    spacing: 3
                    Text { width: dbody.width; text: dp.entry.label; color: win.ink; font.pixelSize: 14; font.weight: Font.Medium }
                    Text { width: dbody.width; text: dp.entry.desc; color: win.mute; font.pixelSize: 13; wrapMode: Text.Wrap }
                }

                Row {
                    spacing: 8
                    Text { anchors.verticalCenter: parent.verticalCenter; text: "现在"; color: win.mute; font.pixelSize: 13 }
                    Rectangle {
                        anchors.verticalCenter: parent.verticalCenter
                        width: modeText.implicitWidth + 16
                        height: 24
                        radius: 12
                        color: win.paper
                        border.width: 1
                        border.color: win.ink
                        Text { id: modeText; anchors.centerIn: parent; text: dp.st.modeLabel; color: win.ink; font.pixelSize: 13; font.weight: Font.Medium }
                        Accessible.role: Accessible.StaticText
                        Accessible.name: "现在的部署方式：" + dp.st.modeLabel
                    }
                    Text { visible: dp.st.modeNote !== ""; anchors.verticalCenter: parent.verticalCenter; text: dp.st.modeNote; color: win.mute; font.pixelSize: 12 }
                }

                Rectangle {
                    id: switchBtn
                    visible: dp.st.available
                    width: switchText.implicitWidth + 28
                    height: 34
                    radius: 8
                    color: win.ink
                    activeFocusOnTab: true
                    Accessible.role: Accessible.Button
                    Accessible.name: switchText.text
                    function go() { panel.deploymentSwitch(dp.st.target); }
                    Keys.onReturnPressed: switchBtn.go()
                    Keys.onSpacePressed: switchBtn.go()
                    Text {
                        id: switchText
                        anchors.centerIn: parent
                        text: (dp.launched ? "再打开一次终端：切换到" : "切换到") + dp.st.targetLabel
                        color: win.paper
                        font.pixelSize: 14
                    }
                    MouseArea { anchors.fill: parent; cursorShape: Qt.PointingHandCursor; onClicked: switchBtn.go() }
                    Rectangle { anchors.fill: parent; anchors.margins: -3; radius: 11; color: "transparent"; border.width: 2; border.color: win.ink; visible: switchBtn.activeFocus }
                }

                Text {
                    visible: dp.launched
                    width: dbody.width
                    text: "终端里正在切换到" + (dp.st.launched === "host" ? "宿主机服务" : "容器") + "。完成后关掉这个窗口再打开，这里会显示新的方式。"
                    color: win.ink
                    font.pixelSize: 13
                    wrapMode: Text.Wrap
                }
                Text {
                    visible: !dp.st.available
                    width: dbody.width
                    text: dp.st.reason
                    color: win.mute
                    font.pixelSize: 13
                    wrapMode: Text.Wrap
                }

                Column {
                    width: dbody.width
                    spacing: 4
                    Text { width: dbody.width; text: dp.st.available ? "按钮运行的命令（也可以自己在终端里运行）" : "装了一键安装脚本以后，切换用的命令"; color: win.mute; font.pixelSize: 12 }
                    Rectangle {
                        width: dbody.width
                        height: cmd.implicitHeight + 16
                        radius: 8
                        color: win.paper
                        border.width: 1
                        border.color: win.line
                        TextEdit {
                            id: cmd
                            x: 10
                            y: 8
                            width: parent.width - 20
                            readOnly: true
                            selectByMouse: true
                            selectionColor: win.ink
                            selectedTextColor: win.paper
                            text: dp.st.command
                            color: win.ink
                            font.family: "monospace"
                            font.pixelSize: 12
                            wrapMode: TextEdit.WrapAtWordBoundaryOrAnywhere
                            Accessible.role: Accessible.StaticText
                            Accessible.name: "切换用的命令"
                        }
                    }
                }
            }
        }
    }

    // A list the user adds to and removes from (the vocabulary page: hotwords as chips, terms as rows with their wrong spellings).
    // The value is the list as JSON text, newest first (src/vocabulary_panel.rs); an add or a remove goes to the files at once and the
    // list comes back re-read. Batch add takes one entry per line and writes nothing when a line is bad. A box to filter shows up
    // once the list is long, and only the first batch is drawn until "show more".
    // The theme library (decision 0075): the themes of the theme site, downloaded only when the button is pressed (the bridge fetches on a thread of its own and
    // publishes the result). The search filters the downloaded list; each tile shows the theme's dark and light card and one or two actions:
    // 安装 / 使用 (install, or install and use), 使用 / 删除 once installed, 更新 when a custom theme of that id has other colours, 使用中 for the one in use.
    component StoreButton: Rectangle {
        id: sb
        property string text: ""
        property string label: sb.text
        property bool primary: false
        property color ink: "#17191d"
        property color paper: "#f2f0ea"
        property color line: "#d9d5c9"
        property color hover: "#e8e5dc"
        signal clicked()
        width: Math.max(sbText.implicitWidth + 18, 44)
        height: 26
        radius: 7
        color: sb.primary ? sb.ink : (sbHit.containsMouse ? sb.hover : sb.paper)
        border.width: sb.primary ? 0 : 1
        border.color: sb.line
        activeFocusOnTab: true
        Accessible.role: Accessible.Button
        Accessible.name: sb.label
        Keys.onReturnPressed: sb.clicked()
        Keys.onSpacePressed: sb.clicked()
        Text { id: sbText; anchors.centerIn: parent; text: sb.text; color: sb.primary ? sb.paper : sb.ink; font.pixelSize: 12 }
        MouseArea { id: sbHit; anchors.fill: parent; hoverEnabled: true; cursorShape: Qt.PointingHandCursor; onClicked: sb.clicked() }
        Rectangle { anchors.fill: parent; anchors.margins: -3; radius: 9; color: "transparent"; border.width: 2; border.color: sb.ink; visible: sb.activeFocus }
    }

    Component {
        id: themeStoreRow
        Item {
            id: ts
            readonly property var entry: parent.entryData
            readonly property var store: backend.parse(backend.values[ts.entry.key], ({ phase: "idle", error: "", url: "", query: "", total: 0, matched: 0, themes: [] }))
            readonly property bool loading: ts.store.phase === "loading"
            readonly property bool ready: ts.store.phase === "ready"
            implicitHeight: sbody.implicitHeight + 32

            Column {
                id: sbody
                x: 18
                y: 16
                width: parent.width - 36
                spacing: 12

                Column {
                    width: sbody.width
                    spacing: 3
                    Row {
                        spacing: 8
                        Text { text: ts.entry.label; color: win.ink; font.pixelSize: 14; font.weight: Font.Medium }
                        Text {
                            visible: ts.ready
                            anchors.verticalCenter: parent.verticalCenter
                            text: ts.store.query !== "" ? ts.store.matched + " / " + ts.store.total + " 套" : ts.store.total + " 套"
                            color: win.mute
                            font.pixelSize: 13
                        }
                    }
                    Text { width: sbody.width; text: ts.entry.desc; color: win.mute; font.pixelSize: 13; wrapMode: Text.Wrap }
                }

                Row {
                    id: storeBar
                    width: sbody.width
                    spacing: 8
                    Rectangle {
                        id: loadBtn
                        width: loadText.implicitWidth + 28
                        height: 34
                        radius: 8
                        color: ts.loading ? win.line : win.ink
                        activeFocusOnTab: !ts.loading
                        Accessible.role: Accessible.Button
                        Accessible.name: loadText.text
                        function go() { if (!ts.loading) panel.themeStoreLoad(); }
                        Keys.onReturnPressed: loadBtn.go()
                        Keys.onSpacePressed: loadBtn.go()
                        Text {
                            id: loadText
                            anchors.centerIn: parent
                            text: ts.loading ? "正在下载…" : ts.ready ? "刷新" : ts.store.phase === "failed" ? "重试" : "浏览主题库"
                            color: ts.loading ? win.mute : win.paper
                            font.pixelSize: 14
                        }
                        MouseArea { anchors.fill: parent; cursorShape: ts.loading ? Qt.ArrowCursor : Qt.PointingHandCursor; onClicked: loadBtn.go() }
                        Rectangle { anchors.fill: parent; anchors.margins: -3; radius: 11; color: "transparent"; border.width: 2; border.color: win.ink; visible: loadBtn.activeFocus }
                    }
                    LineInput {
                        id: storeSearch
                        visible: ts.ready
                        width: storeBar.width - loadBtn.width - storeBar.spacing
                        hint: "搜索：名字、英文名或色系，如 微信、nord、绿"
                        label: "搜索主题库"
                        ink: win.ink; paper: win.paper; line: win.line; mute: win.mute
                        onEdited: panel.themeStoreSearch(storeSearch.text)
                        Component.onCompleted: storeSearch.text = ts.store.query
                    }
                }

                Text {
                    visible: ts.store.phase === "failed"
                    width: sbody.width
                    text: "下载失败：" + ts.store.error
                    color: win.bad
                    font.pixelSize: 13
                    wrapMode: Text.Wrap
                }
                Text {
                    visible: ts.ready && ts.store.matched === 0
                    width: sbody.width
                    text: "没有符合的主题"
                    color: win.mute
                    font.pixelSize: 13
                }

                Flow {
                    visible: ts.ready
                    width: sbody.width
                    spacing: 10
                    Repeater {
                        model: ts.ready ? ts.store.themes : []
                        delegate: Rectangle {
                            id: st
                            required property var modelData
                            readonly property string status: st.modelData.status
                            readonly property bool inUse: st.status === "installed" && st.modelData.current
                            width: 146
                            height: 138
                            radius: 12
                            color: win.paper
                            border.width: st.inUse ? 2 : 1
                            border.color: st.inUse ? win.ink : win.line
                            Accessible.role: Accessible.ListItem
                            Accessible.name: st.modelData.name + "，" + st.modelData.hueLabel + "色系，"
                                             + (st.inUse ? "使用中" : st.status === "installed" ? "已安装" : st.status === "differs" ? "已有同名主题，颜色不同" : "未安装")

                            Row {
                                x: (st.width - width) / 2
                                y: 10
                                spacing: 6
                                MiniCard { sw: st.modelData.dark }
                                MiniCard { sw: st.modelData.light }
                            }
                            Row {
                                x: 10
                                y: 70
                                width: st.width - 20
                                spacing: 6
                                Text {
                                    width: Math.min(implicitWidth, st.width - 20 - hueTag.width - 6)
                                    elide: Text.ElideRight
                                    anchors.verticalCenter: parent.verticalCenter
                                    text: st.modelData.name
                                    color: win.ink
                                    font.pixelSize: 13
                                    font.weight: st.inUse ? Font.Medium : Font.Normal
                                }
                                Rectangle {
                                    id: hueTag
                                    visible: st.modelData.hueLabel !== ""
                                    anchors.verticalCenter: parent.verticalCenter
                                    width: hueText.implicitWidth + 10
                                    height: 16
                                    radius: 8
                                    color: "transparent"
                                    border.width: 1
                                    border.color: win.line
                                    Text { id: hueText; anchors.centerIn: parent; text: st.modelData.hueLabel; color: win.mute; font.pixelSize: 10 }
                                }
                            }
                            Row {
                                x: 10
                                y: 100
                                spacing: 6
                                StoreButton {
                                    visible: st.status === "available"
                                    text: "安装"; label: "安装" + st.modelData.name
                                    ink: win.ink; paper: win.paper; line: win.line; hover: win.hover
                                    onClicked: panel.themeStoreInstall(st.modelData.id, false)
                                }
                                StoreButton {
                                    visible: st.status === "differs"
                                    text: "更新"; label: "用主题库的版本更新" + st.modelData.name
                                    ink: win.ink; paper: win.paper; line: win.line; hover: win.hover
                                    onClicked: panel.themeStoreInstall(st.modelData.id, false)
                                }
                                StoreButton {
                                    visible: !st.inUse && st.status !== "differs"
                                    primary: true
                                    text: "使用"; label: "使用" + st.modelData.name
                                    ink: win.ink; paper: win.paper; line: win.line; hover: win.hover
                                    onClicked: panel.themeStoreInstall(st.modelData.id, true)
                                }
                                Text {
                                    visible: st.inUse
                                    anchors.verticalCenter: parent.verticalCenter
                                    text: "使用中"
                                    color: win.ink
                                    font.pixelSize: 12
                                    font.weight: Font.Medium
                                }
                                StoreButton {
                                    visible: st.status === "installed"
                                    text: "删除"; label: "删除" + st.modelData.name
                                    ink: win.ink; paper: win.paper; line: win.line; hover: win.hover
                                    onClicked: panel.themeStoreRemove(st.modelData.id)
                                }
                            }
                        }
                    }
                }
                Text {
                    visible: ts.ready && ts.store.matched > ts.store.themes.length
                    width: sbody.width
                    text: "只列出前 " + ts.store.themes.length + " 套，输入名字或色系缩小范围"
                    color: win.mute
                    font.pixelSize: 12
                }
            }
        }
    }

    // The picture gallery (the images page): the editor is GalleryEditor.qml; this row only connects it to the bridge. The bridge calls are synchronous, so each one answers on return:
    // whether it was applied (appliedCount went up) and the sentence it left in the status bar.
    Component {
        id: galleryRow
        Item {
            id: gr
            readonly property var entry: parent.entryData
            implicitHeight: gbody.implicitHeight + 32
            QtObject {
                id: galleryApi
                function run(call) {
                    var before = panel.appliedCount;
                    call();
                    return { ok: panel.appliedCount > before, notice: panel.notice, failed: panel.failed };
                }
                function add(text) { return run(function () { panel.galleryAdd(text); }); }
                function paste() { return run(function () { panel.galleryPasteImage(); }); }
                function edit(id, field, value) { return run(function () { panel.galleryEdit(id, field, value); }); }
                function swap(a, b) { return run(function () { panel.gallerySwap(a, b); }); }
                function remove(id) { return run(function () { panel.galleryRemove(id); }); }
            }
            Column {
                id: gbody
                x: 18
                y: 16
                width: parent.width - 36
                spacing: 12
                Column {
                    width: parent.width
                    spacing: 3
                    Text { text: gr.entry.label; color: win.ink; font.pixelSize: 14; font.weight: Font.Medium }
                    Text { width: parent.width; text: gr.entry.desc; color: win.mute; font.pixelSize: 13; wrapMode: Text.Wrap }
                }
                GalleryEditor {
                    id: editor
                    width: parent.width
                    gallery: backend.parse(backend.values[gr.entry.key], ({ pictures: [], error: "", unreadable: false, focus: "", seq: 0 }))
                    prefix: backend.values["images_prefix"] || "#"
                    imagesOn: backend.values["images"] === "on"
                    api: galleryApi
                    pal: ({ ink: win.ink, paper: win.paper, card: win.card, well: win.well, line: win.line, mute: win.mute, faint: win.faint,
                            good: win.good, bad: win.bad, live: win.live, inkMute: win.inkMute, hover: win.hover })
                }
            }
        }
    }

    Component {
        id: listRow
        Item {
            id: ls
            readonly property var entry: parent.entryData
            readonly property bool isTerms: ls.entry.extra.kind === "terms"
            readonly property var items: backend.parse(backend.values[ls.entry.key], [])
            property bool bulk: win.snapshotBulk
            property string filter: ""
            property int limit: 40
            readonly property var matches: ls.filtered(ls.items, ls.filter)
            readonly property var shownItems: ls.matches.slice(0, ls.limit)

            function filtered(list, f) {
                var needle = String(f).trim().toLowerCase();
                if (needle === "") return list;
                return list.filter(function (it) {
                    return (it.text + " " + (it.sub || "") + " " + (it.wrongs || []).join(" ")).toLowerCase().indexOf(needle) >= 0;
                });
            }
            // the calls are synchronous: the bridge has done the write (and published the result) when they return
            function add() {
                var before = panel.appliedCount;
                backend.vocabAdd(ls.entry.key, first.text, ls.isTerms ? second.text : "");
                if (panel.appliedCount > before) { first.text = ""; second.text = ""; first.focusInput(); }
            }
            function addBulk() {
                var before = panel.appliedCount;
                backend.vocabImport(ls.entry.key, bulkText.text);
                if (panel.appliedCount > before) { bulkText.text = ""; ls.bulk = false; }
            }
            implicitHeight: lbody.implicitHeight + 32
            Component.onCompleted: win.vocabLists[ls.entry.key] = lflick
            Component.onDestruction: if (win.vocabLists[ls.entry.key] === lflick) delete win.vocabLists[ls.entry.key]

            Column {
                id: lbody
                x: 18
                y: 16
                width: parent.width - 36
                spacing: 12

                Column {
                    width: lbody.width
                    spacing: 3
                    Row {
                        spacing: 8
                        Text { text: ls.entry.label; color: win.ink; font.pixelSize: 14; font.weight: Font.Medium }
                        Text { text: ls.items.length + " 条"; color: win.mute; font.pixelSize: 13; anchors.verticalCenter: parent.verticalCenter }
                    }
                    Text { width: lbody.width; text: ls.entry.desc; color: win.mute; font.pixelSize: 13; wrapMode: Text.Wrap }
                }

                // add one: hotwords take a word; terms take the right spelling and what it is often heard as
                Row {
                    id: addRow
                    width: lbody.width
                    spacing: 8
                    readonly property real avail: lbody.width - addBtn.width - addRow.spacing * (ls.isTerms ? 2 : 1)
                    LineInput {
                        id: first
                        width: ls.isTerms ? Math.floor(addRow.avail * 0.38) : addRow.avail
                        hint: ls.entry.extra.placeholder
                        label: ls.entry.label + (ls.isTerms ? "：正确写法" : "")
                        ink: win.ink; paper: win.paper; line: win.line; mute: win.mute
                        onSubmitted: { if (ls.isTerms && second.text === "") second.focusInput(); else ls.add(); }
                    }
                    LineInput {
                        id: second
                        visible: ls.isTerms
                        width: ls.isTerms ? addRow.avail - first.width : 0
                        hint: ls.isTerms ? ls.entry.extra.placeholderSecond : ""
                        label: ls.entry.label + "：常被听成的写法"
                        ink: win.ink; paper: win.paper; line: win.line; mute: win.mute
                        onSubmitted: ls.add()
                    }
                    Rectangle {
                        id: addBtn
                        width: 64
                        height: 34
                        radius: 8
                        color: win.ink
                        activeFocusOnTab: true
                        Accessible.role: Accessible.Button
                        Accessible.name: "添加" + ls.entry.label
                        Keys.onReturnPressed: ls.add()
                        Keys.onSpacePressed: ls.add()
                        Text { anchors.centerIn: parent; text: "添加"; color: win.paper; font.pixelSize: 14 }
                        MouseArea { anchors.fill: parent; cursorShape: Qt.PointingHandCursor; onClicked: ls.add() }
                        Rectangle { anchors.fill: parent; anchors.margins: -3; radius: 11; color: "transparent"; border.width: 2; border.color: win.ink; visible: addBtn.activeFocus }
                    }
                }

                Item {
                    width: batchText.width
                    height: 22
                    Accessible.role: Accessible.Button
                    Accessible.name: ls.bulk ? "收起批量添加" : "批量添加"
                    Text {
                        id: batchText
                        anchors.verticalCenter: parent.verticalCenter
                        text: ls.bulk ? "收起批量添加" : "批量添加…"
                        color: win.ink
                        font.pixelSize: 13
                        font.underline: batchArea.containsMouse
                    }
                    MouseArea { id: batchArea; anchors.fill: parent; hoverEnabled: true; cursorShape: Qt.PointingHandCursor; onClicked: ls.bulk = !ls.bulk }
                }

                Column {
                    visible: ls.bulk
                    width: lbody.width
                    spacing: 8
                    Text { width: lbody.width; text: ls.entry.extra.bulkHint; color: win.mute; font.pixelSize: 13; wrapMode: Text.Wrap }
                    Rectangle {
                        width: lbody.width
                        height: 120
                        radius: 8
                        color: win.paper
                        border.width: 1
                        border.color: bulkText.activeFocus ? win.ink : win.line
                        Flickable {
                            id: bf
                            anchors.fill: parent
                            anchors.margins: 10
                            clip: true
                            contentWidth: width
                            contentHeight: bulkText.height
                            boundsBehavior: Flickable.StopAtBounds
                            WheelBoost { flickable: bf; step: 1.0; bubbleAtBounds: true }
                            TextEdit {
                                id: bulkText
                                width: bf.width
                                height: Math.max(bf.height, bulkText.contentHeight)
                                color: win.ink
                                font.pixelSize: 14
                                wrapMode: TextEdit.Wrap
                                selectByMouse: true
                                selectionColor: win.ink
                                selectedTextColor: win.paper
                                Accessible.role: Accessible.EditableText
                                Accessible.name: ls.entry.label + "批量添加"
                                onCursorRectangleChanged: {
                                    var r = bulkText.cursorRectangle;
                                    if (r.y < bf.contentY) bf.contentY = r.y;
                                    else if (r.y + r.height > bf.contentY + bf.height) bf.contentY = r.y + r.height - bf.height;
                                }
                                Text {
                                    visible: bulkText.text === "" && !bulkText.inputMethodComposing
                                    text: ls.entry.extra.bulkExample
                                    color: win.mute
                                    opacity: 0.7
                                    font: bulkText.font
                                }
                            }
                        }
                    }
                    Rectangle {
                        id: bulkBtn
                        width: 96
                        height: 34
                        radius: 8
                        color: win.ink
                        activeFocusOnTab: true
                        Accessible.role: Accessible.Button
                        Accessible.name: "添加这些"
                        Keys.onReturnPressed: ls.addBulk()
                        Keys.onSpacePressed: ls.addBulk()
                        Text { anchors.centerIn: parent; text: "添加这些"; color: win.paper; font.pixelSize: 14 }
                        MouseArea { anchors.fill: parent; cursorShape: Qt.PointingHandCursor; onClicked: ls.addBulk() }
                        Rectangle { anchors.fill: parent; anchors.margins: -3; radius: 11; color: "transparent"; border.width: 2; border.color: win.ink; visible: bulkBtn.activeFocus }
                    }
                }

                LineInput {
                    id: filterBox
                    visible: ls.items.length > 8
                    width: lbody.width
                    hint: "在 " + ls.items.length + " 条里筛选"
                    label: ls.entry.label + "筛选"
                    ink: win.ink; paper: win.paper; line: win.line; mute: win.mute
                    onTextChanged: { ls.filter = filterBox.text; ls.limit = 40; }
                }

                Text {
                    visible: ls.items.length === 0 || ls.matches.length === 0
                    width: lbody.width
                    text: ls.items.length === 0 ? ls.entry.extra.empty : "没有匹配的条目"
                    color: win.mute
                    font.pixelSize: 13
                }

                // the lists scroll inside a box of fixed height, so a long list never makes the page itself long;
                // the next batch is shown when the end comes into view
                Rectangle {
                    id: listBox
                    visible: ls.matches.length > 0
                    width: lbody.width
                    height: Math.min(lflick.contentHeight, 240) + 16
                    radius: 8
                    color: "transparent"
                    border.width: 1
                    border.color: win.line
                    Flickable {
                        id: lflick
                        anchors.fill: parent
                        anchors.margins: 8
                        clip: true
                        contentWidth: width
                        contentHeight: lcol.height
                        boundsBehavior: Flickable.StopAtBounds
                        flickableDirection: Flickable.VerticalFlick
                        WheelBoost { flickable: lflick; step: 1.2; bubbleAtBounds: true }
                        function fill() {
                            if (ls.matches.length > ls.limit && lflick.contentHeight - lflick.contentY - lflick.height < 120) ls.limit += 40;
                        }
                        onContentYChanged: lflick.fill()
                        onContentHeightChanged: lflick.fill()
                        Column {
                            id: lcol
                            width: lflick.width - 10
                            spacing: 8
                            // hotwords: chips
                            Flow {
                                visible: !ls.isTerms
                                width: lcol.width
                                spacing: 8
                                Repeater {
                                    model: ls.isTerms ? [] : ls.shownItems
                                    delegate: Rectangle {
                                        id: hw
                                        required property var modelData
                                        width: Math.min(hwRow.width + 20, lcol.width)
                                        height: 28
                                        radius: 14
                                        color: win.paper
                                        border.width: 1
                                        border.color: win.line
                                        Row {
                                            id: hwRow
                                            x: 10
                                            anchors.verticalCenter: parent.verticalCenter
                                            spacing: 6
                                            Text { text: hw.modelData.text; color: win.ink; font.pixelSize: 13 }
                                            Text { visible: hw.modelData.sub !== ""; text: hw.modelData.sub; color: win.mute; font.pixelSize: 12 }
                                            Cross {
                                                anchors.verticalCenter: parent.verticalCenter
                                                tint: win.mute
                                                label: "删除热词 " + hw.modelData.text
                                                onClicked: backend.vocabRemove(ls.entry.key, hw.modelData.id, "")
                                            }
                                        }
                                    }
                                }
                            }

                            // terms: one block per right spelling, its wrong spellings as chips that can go one by one
                            Column {
                                visible: ls.isTerms
                                width: lcol.width
                                spacing: 8
                                Repeater {
                                    model: ls.isTerms ? ls.shownItems : []
                                    delegate: Rectangle {
                                        id: tm
                                        required property var modelData
                                        width: lcol.width
                                        height: tmCol.height + 20
                                        radius: 8
                                        color: win.paper
                                        border.width: 1
                                        border.color: win.line
                                        Column {
                                            id: tmCol
                                            x: 12
                                            y: 10
                                            width: parent.width - 24
                                            spacing: 6
                                            Item {
                                                width: tmCol.width
                                                height: 20
                                                Text {
                                                    anchors.verticalCenter: parent.verticalCenter
                                                    width: Math.min(implicitWidth, tmCol.width - 56)
                                                    elide: Text.ElideRight
                                                    text: tm.modelData.text
                                                    color: win.ink
                                                    font.pixelSize: 14
                                                    font.weight: Font.DemiBold
                                                }
                                                Item {
                                                    anchors.right: parent.right
                                                    anchors.verticalCenter: parent.verticalCenter
                                                    width: delText.width
                                                    height: 20
                                                    Accessible.role: Accessible.Button
                                                    Accessible.name: "删除术语 " + tm.modelData.text
                                                    Text { id: delText; anchors.verticalCenter: parent.verticalCenter; text: "删除"; color: win.mute; font.pixelSize: 13; font.underline: delArea.containsMouse }
                                                    MouseArea { id: delArea; anchors.fill: parent; hoverEnabled: true; cursorShape: Qt.PointingHandCursor; onClicked: backend.vocabRemove(ls.entry.key, tm.modelData.id, "") }
                                                }
                                            }
                                            Flow {
                                                width: tmCol.width
                                                spacing: 6
                                                Repeater {
                                                    model: tm.modelData.wrongs
                                                    delegate: Rectangle {
                                                        id: wr
                                                        required property var modelData
                                                        width: Math.min(wrRow.width + 18, tmCol.width)
                                                        height: 26
                                                        radius: 13
                                                        color: win.card
                                                        border.width: 1
                                                        border.color: win.line
                                                        Row {
                                                            id: wrRow
                                                            x: 9
                                                            anchors.verticalCenter: parent.verticalCenter
                                                            spacing: 5
                                                            Text { text: wr.modelData; color: win.ink; font.pixelSize: 13 }
                                                            Cross {
                                                                anchors.verticalCenter: parent.verticalCenter
                                                                tint: win.mute
                                                                label: "删除误识别写法 " + wr.modelData
                                                                onClicked: backend.vocabRemove(ls.entry.key, tm.modelData.id, wr.modelData)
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
                    }
                    Rectangle {   // where the list is scrolled to, only when it is longer than the box
                        visible: lflick.contentHeight > lflick.height + 1
                        anchors.right: parent.right
                        anchors.rightMargin: 3
                        y: 8 + lflick.visibleArea.yPosition * lflick.height
                        width: 4
                        height: Math.max(24, lflick.visibleArea.heightRatio * lflick.height)
                        radius: 2
                        color: win.mute
                        opacity: 0.5
                    }
                }
            }
        }
    }

    // Read-only text under its label; the value can be selected and copied.
    Component {
        id: infoRow
        Item {
            id: inf
            readonly property var entry: parent.entryData
            implicitHeight: ibody.implicitHeight + 32
            Column {
                id: ibody
                x: 18
                y: 16
                width: parent.width - 36
                spacing: 12
                Column {
                    width: ibody.width
                    spacing: 3
                    Text { width: ibody.width; text: inf.entry.label; color: win.ink; font.pixelSize: 14; font.weight: Font.Medium }
                    Text { width: ibody.width; text: inf.entry.desc; color: win.mute; font.pixelSize: 13; wrapMode: Text.Wrap }
                }
                Rectangle {
                    width: ibody.width
                    height: value.implicitHeight + 20
                    radius: 8
                    color: win.paper
                    border.width: 1
                    border.color: win.line
                    TextEdit {
                        id: value
                        x: 12
                        y: 10
                        width: parent.width - 24
                        readOnly: true
                        selectByMouse: true
                        selectionColor: win.ink
                        selectedTextColor: win.paper
                        text: backend.values[inf.entry.key]
                        color: win.ink
                        font.pixelSize: 13
                        wrapMode: TextEdit.WrapAnywhere
                        Accessible.role: Accessible.StaticText
                        Accessible.name: inf.entry.label
                    }
                }
            }
        }
    }

    // The further stop keys of continuous recording: the voice key is always one and cannot be switched off; the others are chips, up to the limit.
    Component {
        id: keysRow
        Item {
            id: kr
            readonly property var entry: parent.entryData
            readonly property string value: backend.values[kr.entry.key] || ""
            readonly property var picked: kr.value === "" || kr.value === kr.entry.extra.none ? [] : kr.value.split(",")
            readonly property string voiceKey: backend.values["sc_voice_key"] || "Alt_R"
            readonly property var others: kr.picked.filter(function (k) { return k !== kr.voiceKey })
            readonly property bool full: kr.others.length >= kr.entry.extra.max
            // the listed choices, then whatever else the file names, so that it can be switched off here
            readonly property var chips: {
                var known = kr.entry.choices.filter(function (c) { return c.value !== kr.voiceKey });
                var names = kr.entry.choices.map(function (c) { return c.value });
                return known.concat(kr.others.filter(function (k) { return names.indexOf(k) < 0 }).map(function (k) { return { value: k, label: k } }));
            }
            function voiceLabel() {
                var found = kr.entry.extra.voiceKeys.filter(function (c) { return c.value === kr.voiceKey });
                return found.length > 0 ? found[0].label : kr.voiceKey;
            }
            function toggle(name) {
                var next = kr.picked.slice();
                var at = next.indexOf(name);
                if (at >= 0) next.splice(at, 1);
                else if (!kr.full) next.push(name);
                else return;
                backend.setValue(kr.entry.key, next.length > 0 ? next.join(",") : kr.entry.extra.none);
            }
            implicitHeight: krBody.implicitHeight + 32
            Column {
                id: krBody
                x: 18
                y: 16
                width: parent.width - 36
                spacing: 10
                Column {
                    width: krBody.width
                    spacing: 3
                    Text { width: krBody.width; text: kr.entry.label; color: win.ink; font.pixelSize: 14; font.weight: Font.Medium }
                    Text { width: krBody.width; text: kr.entry.desc; color: win.mute; font.pixelSize: 13; wrapMode: Text.Wrap }
                }
                Text { text: "已用 " + (kr.others.length + 1) + " / " + (kr.entry.extra.max + 1); color: win.mute; font.pixelSize: 13 }
                Flow {
                    width: krBody.width
                    spacing: 6
                    Rectangle {
                        height: 28
                        width: fixedText.implicitWidth + 22
                        radius: 7
                        color: win.ink
                        opacity: 0.55
                        Accessible.role: Accessible.StaticText
                        Accessible.name: fixedText.text
                        Text { id: fixedText; anchors.centerIn: parent; text: kr.voiceLabel() + "（语音键）"; color: win.paper; font.pixelSize: 13 }
                    }
                    Repeater {
                        model: kr.chips
                        delegate: Rectangle {
                            id: keyChip
                            required property var modelData
                            readonly property bool on: kr.picked.indexOf(keyChip.modelData.value) >= 0
                            readonly property bool usable: keyChip.on || !kr.full
                            height: 28
                            width: keyChipText.implicitWidth + 22
                            radius: 7
                            color: keyChip.on ? win.ink : win.paper
                            border.width: 1
                            border.color: keyChip.on || (keyChipArea.containsMouse && keyChip.usable) || keyChip.activeFocus ? win.ink : win.line
                            opacity: keyChip.usable ? 1 : 0.4
                            activeFocusOnTab: keyChip.usable
                            Accessible.role: Accessible.CheckBox
                            Accessible.name: kr.entry.label + " " + keyChip.modelData.label
                            Accessible.checked: keyChip.on
                            Keys.onSpacePressed: kr.toggle(keyChip.modelData.value)
                            Keys.onReturnPressed: kr.toggle(keyChip.modelData.value)
                            Text { id: keyChipText; anchors.centerIn: parent; text: keyChip.modelData.label; color: keyChip.on ? win.paper : win.ink; font.pixelSize: 13 }
                            MouseArea {
                                id: keyChipArea
                                anchors.fill: parent
                                hoverEnabled: true
                                cursorShape: keyChip.usable ? Qt.PointingHandCursor : Qt.ArrowCursor
                                onClicked: kr.toggle(keyChip.modelData.value)
                            }
                        }
                    }
                }
            }
        }
    }

    // A listed shortcut: its key caps, the function it triggers and when it applies. Read only, except the row that has choices
    // (the push-to-talk key): it gets a row of key chips to pick the key from, written to the file the frontends read. The other rows
    // have no MouseArea, no TextEdit and no focus, so a click on them or a key pressed on the page changes nothing.
    Component {
        id: shortcutRow
        Item {
            id: sk
            readonly property var entry: parent.entryData
            readonly property bool editable: sk.entry.choices.length > 0
            readonly property var picked: {
                var cs = sk.entry.choices;
                for (var i = 0; i < cs.length; i++)
                    if (cs[i].value === backend.values[sk.entry.key]) return cs[i];
                return null;
            }
            // for the editable row the value is the key name; show its label, or the name as written when it is not in the list
            readonly property var caps: win.keyCaps(sk.editable ? (sk.picked ? sk.picked.label : backend.values[sk.entry.key]) : backend.values[sk.entry.key])
            readonly property bool overridden: backend.overrides[sk.entry.key] !== undefined
            implicitHeight: skBody.height + 28
            Item {
                id: skBody
                x: 18
                y: 14
                width: parent.width - 36
                height: Math.max(capFlow.height, skText.height)
                Flow {
                    id: capFlow
                    width: 180
                    spacing: 5
                    Repeater {
                        model: sk.caps
                        delegate: Item {
                            required property var modelData
                            width: modelData.sep ? sepText.implicitWidth : capBox.width
                            height: 26
                            Text {
                                id: sepText
                                visible: modelData.sep
                                anchors.verticalCenter: parent.verticalCenter
                                text: modelData.text
                                color: win.mute
                                font.pixelSize: 13
                            }
                            Rectangle {
                                id: capBox
                                visible: !modelData.sep
                                height: 26
                                width: capText.implicitWidth + 16
                                radius: 6
                                color: win.card
                                border.width: 1
                                border.color: win.line
                                Text {
                                    id: capText
                                    anchors.centerIn: parent
                                    text: modelData.text
                                    color: win.ink
                                    font.pixelSize: 13
                                    font.weight: Font.Medium
                                }
                            }
                        }
                    }
                }
                Column {
                    id: skText
                    x: 198
                    width: skBody.width - 198
                    spacing: 3
                    Text { width: skText.width; text: sk.entry.label; color: win.ink; font.pixelSize: 14; font.weight: Font.Medium }
                    Text { width: skText.width; text: sk.entry.desc; color: win.mute; font.pixelSize: 13; wrapMode: Text.Wrap }
                    Text {
                        visible: sk.overridden
                        width: skText.width
                        text: "来自环境变量 " + sk.entry.env + "，当前生效：" + backend.values[sk.entry.key]
                        color: win.mute
                        font.pixelSize: 13
                        wrapMode: Text.Wrap
                    }
                    Flow {
                        id: keyChoices
                        visible: sk.editable
                        width: skText.width
                        spacing: 6
                        topPadding: 6
                        Repeater {
                            model: sk.editable ? sk.entry.choices : []
                            delegate: Rectangle {
                                id: chip
                                required property var modelData
                                readonly property bool on: sk.picked !== null && sk.picked.value === chip.modelData.value
                                height: 28
                                width: chipText.implicitWidth + 22
                                radius: 7
                                color: chip.on ? win.ink : win.paper
                                border.width: 1
                                border.color: chip.on ? win.ink : win.line
                                activeFocusOnTab: true
                                Accessible.role: Accessible.RadioButton
                                Accessible.name: chip.modelData.label
                                Accessible.checked: chip.on
                                Keys.onSpacePressed: backend.setValue(sk.entry.key, chip.modelData.value)
                                Keys.onReturnPressed: backend.setValue(sk.entry.key, chip.modelData.value)
                                Text {
                                    id: chipText
                                    anchors.centerIn: parent
                                    text: chip.modelData.label
                                    color: chip.on ? win.paper : win.ink
                                    font.pixelSize: 13
                                }
                                MouseArea {
                                    anchors.fill: parent
                                    cursorShape: Qt.PointingHandCursor
                                    onClicked: backend.setValue(sk.entry.key, chip.modelData.value)
                                }
                                Rectangle {
                                    anchors.fill: parent
                                    anchors.margins: -3
                                    radius: 10
                                    color: "transparent"
                                    border.width: 2
                                    border.color: win.ink
                                    visible: chip.activeFocus
                                }
                            }
                        }
                    }
                    Text {
                        visible: sk.editable && sk.picked === null && !sk.overridden
                        width: skText.width
                        text: "文件里的键是 " + backend.values[sk.entry.key] + "，不在上面的选项中，目前按它生效；选一项即可换掉。"
                        color: win.mute
                        font.pixelSize: 13
                        wrapMode: Text.Wrap
                    }
                }
            }
        }
    }

    // ---- snapshot mode (--settings-snapshot <dir>): render every page, a search, an empty search and one edit; write PNG + state ----
    QtObject {
        id: snapshot
        property var steps: []
        property int index: -1

        function plan() {
            var out = [], pages = backend.pages;
            // fraction: how far the page is scrolled (0 top, 1 bottom); height: a taller window to see the whole page at once
            for (var i = 0; i < pages.length; i++)
                out.push({ name: i === 0 ? "settings" : "settings-" + pages[i].id, page: pages[i].id, stage: "overview", query: "", scroll: 0 });
            out.push({ name: "settings-lifecycle-captured", page: "lifecycle", stage: "captured", query: "", scroll: 0 });
            out.push({ name: "settings-lifecycle-selecting", page: "lifecycle", stage: "selecting", query: "", scroll: 0 });
            out.push({ name: "settings-lifecycle-finalizing", page: "lifecycle", stage: "finalizing", query: "", scroll: 0 });
            // a hook or tap position on the timeline opens that hook's own settings
            out.push({ name: "settings-lifecycle-vocab", page: "lifecycle", stage: "vocab", query: "", scroll: 0, height: 2800 });
            out.push({ name: "settings-lifecycle-postprocess", page: "lifecycle", stage: "postprocess", query: "", scroll: 0, height: 1400 });
            out.push({ name: "settings-lifecycle-translate", page: "lifecycle", stage: "translate", query: "", scroll: 0, height: 1400 });
            out.push({ name: "settings-lifecycle-suffix", page: "lifecycle", stage: "suffix", query: "", scroll: 0, height: 1400 });
            out.push({ name: "settings-lifecycle-committed", page: "lifecycle", stage: "committed", query: "", scroll: 0 });
            out.push({ name: "settings-lifecycle-appearance", page: "lifecycle", stage: "appearance", query: "", scroll: 0, height: 1400 });
            out.push({ name: "settings-lifecycle-full", page: "lifecycle", stage: "overview", query: "", scroll: 0, height: 1600 });
            // the lifecycle page at the window size a screen of each kind opens it at (win.fitSize of its usable area, a 48 px panel taken off):
            // nothing may be elided, painted past its box or pushed out of the window, so nobody has to drag the window bigger
            var screens = [[800, 600], [1024, 600], [1280, 720], [1366, 768], [1440, 900], [1920, 1080], [2560, 1440], [3840, 2160]];
            var stageIds = ["overview", "captured", "recognizing", "merging", "selecting", "finalizing", "committed", "appearance", "vocab", "postprocess", "translate", "suffix"];
            for (var r = 0; r < screens.length; r++) {
                var fit = win.fitSize(screens[r][0], screens[r][1] - 48);
                var every = r === 0 || r === 3 || r === 6;
                for (var g = 0; g < (every ? stageIds.length : 1); g++)
                    out.push({ name: "res-" + screens[r][0] + "x" + screens[r][1] + "-" + stageIds[g], page: "lifecycle", stage: stageIds[g], query: "", scroll: 0,
                               width: fit.w, height: fit.h, screen: screens[r] });
            }
            out.push({ name: "settings-shortcuts-full", page: "shortcuts", stage: "overview", query: "", scroll: 0, height: 2000 });
            out.push({ name: "settings-maintenance-full", page: "maintenance", stage: "overview", query: "", scroll: 0, height: 1300 });
            out.push({ name: "settings-pinyin-full", page: "pinyin", stage: "overview", query: "", scroll: 0, height: 4200 });
            // a profile whose engine the (sample) gateway lacks can still be chosen: the file gets the whole list, the card says what is missing
            out.push({ name: "settings-pinyin-profile", page: "pinyin", stage: "overview", query: "", scroll: 0, height: 3400,
                       act: function () { panel.setValue("pinyin_profile", "balanced"); } });
            // the pinyin lifecycle: the same timeline, each position with its own settings (decision 0071)
            out.push({ name: "settings-pinyin-composing", page: "pinyin", stage: "composing", query: "", scroll: 0, height: 1800 });
            out.push({ name: "settings-pinyin-committed", page: "pinyin", stage: "committed", query: "", scroll: 0, height: 1400 });
            out.push({ name: "settings-pinyin-decision-log", page: "pinyin", stage: "decision-log", query: "", scroll: 0, height: 1400 });
            out.push({ name: "settings-pinyin-outcome-stats", page: "pinyin", stage: "outcome-stats", query: "", scroll: 0, height: 1400 });
            // the totals on the ending chips follow the page: this one is the pinyin page's, the voice overview's own are the voice ones
            out.push({ name: "settings-pinyin-edited", page: "pinyin", stage: "overview", query: "", scroll: 0, height: 1800,
                       act: function () { panel.setValue("pinyin_tap_outcome_stats", "off"); } });
            out.push({ name: "settings-search", page: "", stage: "overview", query: "屏幕", scroll: 0 });
            out.push({ name: "settings-empty", page: "", stage: "overview", query: "zzzz", scroll: 0 });
            // the gallery page through the real invocables: three sample pictures (written by the test into <snapshot dir>/samples), a title and keywords, then a number that is taken
            out.push({ name: "settings-images-edited", page: "images", stage: "overview", query: "", scroll: 0, width: 1180, height: 1500,
                       act: function () {
                           var dir = panel.snapshotDir + "/samples/";
                           panel.galleryAdd(dir + "cat.png\n" + dir + "dog.png\n" + dir + "fish.png");
                           var list = JSON.parse(backend.values.gallery).pictures;
                           panel.galleryEdit(list[0].id, "title", "开心的猫");
                           panel.galleryEdit(list[0].id, "keywords", JSON.stringify(["开心", "猫", "女=nv/ru"]));
                           panel.galleryEdit(list[1].id, "keywords", JSON.stringify(["狗狗"]));
                           panel.setValue("images", "on");
                       } });
            out.push({ name: "settings-images-refused", page: "images", stage: "overview", query: "", scroll: 0, width: 1180, height: 1500,
                       act: function () {
                           var list = JSON.parse(backend.values.gallery).pictures;
                           panel.galleryEdit(list[1].id, "number", "1");
                       } });
            // an edit through the real invocables: another sound style, another screen in the order, the size (the environment may hold it),
            // one more speech engine switched on, and the voice post-processing master switch on
            out.push({ name: "settings-edited", page: "lifecycle", stage: "overview", query: "", scroll: 0, height: 1600,
                       act: function () {
                           panel.setValue("sound_style", "glass"); panel.toggleScreen(3); panel.setValue("size", "large"); panel.setValue("engine_qwen", "on");
                           panel.setValue("suffix_text", "这段信息来自于语音识别"); panel.setValue("suffix_enabled", "on");
                           panel.setValue("postprocess_enabled", "on");
                       } });
            // the vocabulary section (the vocabulary position on the lifecycle timeline, before Selecting) through the real invocables
            out.push({ name: "settings-vocabulary-edited", page: "lifecycle", stage: "vocab", query: "", scroll: 0, height: 2800,
                       act: function () {
                           panel.vocabAdd("hotwords", "HagiCode", ""); panel.vocabRemove("hotwords", "万象", "");
                           panel.vocabAdd("terms", "Gateway", "盖特维，盖特威"); panel.vocabRemove("terms", "拼说", "品说");
                       } });
            out.push({ name: "settings-vocabulary-refused", page: "lifecycle", stage: "vocab", query: "", scroll: 0, height: 2800,
                       act: function () { panel.vocabImport("terms", "好的 | 蒿的\n这一行不对\n"); } });
            out.push({ name: "settings-vocabulary-bulk", page: "lifecycle", stage: "vocab", query: "", scroll: 0, height: 2800,
                       act: function () { win.snapshotBulk = true; } });
            // long lists: the page stays short (each list scrolls inside its own box), and scrolling a list to its end shows the next batch
            out.push({ name: "settings-vocabulary-many", page: "lifecycle", stage: "vocab", query: "", scroll: 0, height: 900,
                       act: function () {
                           win.snapshotBulk = false;
                           var h = [], t = [];
                           for (var i = 0; i < 300; i++) h.push("热词" + i);
                           for (var j = 0; j < 80; j++) t.push("术语" + j + " | 误写" + j + " | 误写二" + j);
                           panel.vocabImport("hotwords", h.join("\n")); panel.vocabImport("terms", t.join("\n"));
                       } });
            out.push({ name: "settings-vocabulary-many-scrolled", page: "lifecycle", stage: "vocab", query: "", scroll: 0, height: 900,
                       act: function () { win.vocabLists.hotwords.contentY = win.vocabLists.hotwords.contentHeight; win.vocabLists.terms.contentY = 150; } });
            // responsive layout: a maximised-size window (two columns), a mid-size one (one column, a sidebar) and a narrow one (header strip)
            out.push({ name: "settings-wide", page: "lifecycle", stage: "overview", query: "", scroll: 0, width: 1400, height: 900 });
            out.push({ name: "settings-wide-translate", page: "lifecycle", stage: "translate", query: "", scroll: 0, width: 1400, height: 1300 });
            out.push({ name: "settings-wide-pinyin", page: "pinyin", stage: "overview", query: "", scroll: 0, width: 1400, height: 1500 });
            out.push({ name: "settings-mid", page: "lifecycle", stage: "overview", query: "", scroll: 0, width: 960, height: 800 });
            out.push({ name: "settings-compact", page: "lifecycle", stage: "overview", query: "", scroll: 0, width: 560, height: 800 });
            out.push({ name: "settings-compact-pinyin", page: "pinyin", stage: "overview", query: "", scroll: 0, width: 560, height: 2600 });
            out.push({ name: "settings-wide-images", page: "images", stage: "overview", query: "", scroll: 0, width: 1400, height: 1500 });
            out.push({ name: "settings-compact-images", page: "images", stage: "overview", query: "", scroll: 0, width: 560, height: 2600 });
            out.push({ name: "settings-compact-search", page: "", stage: "overview", query: "屏幕", scroll: 0, width: 560, height: 800 });
            // the theme library (decision 0075) through the real invocables: the test points PINSHUO_THEME_INDEX_URL at a local index, so nothing goes to the network.
            // The download runs on a thread of its own; a local file is back long before the step settles. Then a search by colour family and an install (not used,
            // so the steps below still see the configured theme).
            out.push({ name: "settings-theme-store", page: "general", stage: "overview", query: "", scroll: 0, width: 1000, height: 1400,
                       act: function () { panel.themeStoreLoad(); } });
            out.push({ name: "settings-theme-store-installed", page: "general", stage: "overview", query: "", scroll: 0, width: 1000, height: 1600,
                       act: function () { panel.themeStoreSearch("绿"); panel.themeStoreInstall("wechat", false); } });
            // the panel follows the theme system: a dark variant of another theme, picked on the general page, recolours the whole window at once.
            // Last on purpose: the choice stays, and every step above is measured against the one theme the test configured.
            out.push({ name: "settings-themed", page: "general", stage: "overview", query: "", scroll: 0, width: 1000, height: 800,
                       act: function () { panel.setValue("candidate_theme", "moss"); panel.setValue("candidate_scheme", "dark"); } });
            return out;
        }

        // Everything the user could not read in full: a Text that is elided, one that paints wider than its box, and any visible item that
        // sticks out of the window sideways. Walks the sidebar and the page.
        function clipReport() {
            var out = [], seen = [];
            function walk(it) {
                if (!it || !it.visible || it.objectName === "previewSample" || seen.indexOf(it) >= 0) return;
                seen.push(it);
                if (it.truncated === true) out.push("elided: " + String(it.text).substring(0, 24));
                else if (it.paintedWidth !== undefined && it.width > 0 && it.paintedWidth > it.width + 1 && it.wrapMode === Text.NoWrap)
                    out.push("overflow: " + String(it.text).substring(0, 24));
                if (it.width > 0 && it.height > 0 && it.opacity > 0) {
                    var r = it.mapToItem(win.contentItem, it.width, 0).x, l = it.mapToItem(win.contentItem, 0, 0).x;
                    if (r > win.width + 1 || l < -1) out.push("outside: " + (it.text !== undefined ? String(it.text).substring(0, 24) : String(it)) + " " + Math.round(l) + ".." + Math.round(r));
                }
                var kids = it.children || [];
                for (var i = 0; i < kids.length; i++) walk(kids[i]);
                if (it.contentItem && it.contentItem !== it) walk(it.contentItem);
            }
            walk(sidebar);
            walk(pane);
            return out.filter(function (v, i, a) { return a.indexOf(v) === i; });
        }

        // Where each position of the lifecycle timeline is in the window (top to bottom), and its switch: the order has to read as the order of the stages.
        function timelineReport() {
            var out = [];
            for (var i = 0; i < nodeRepeater.count; i++) {
                var it = nodeRepeater.itemAt(i);
                if (!it) continue;
                var at = it.mapToItem(win.contentItem, 0, 0);
                out.push({ id: it.modelData.id, kind: it.modelData.kind, x: Math.round(at.x), y: Math.round(at.y), width: Math.round(it.width), height: Math.round(it.height), toggle: !!it.toggle, on: it.on, chosen: it.chosen });
            }
            return out;
        }

        function begin() { snapshot.steps = snapshot.plan(); snapshot.index = -1; startTimer.start(); }

        function next() {
            snapshot.index++;
            if (snapshot.index >= snapshot.steps.length) { panel.writeSnapshotFile("done", "ok\n"); return; }
            var st = snapshot.steps[snapshot.index];
            win.width = st.width || 780;     // the old steps keep the size they were written for; the responsive ones name their own
            win.height = st.height || 620;
            if (st.act) st.act();
            search.text = st.query;
            if (st.page !== "") win.pageId = st.page;
            if (st.stage) win.lifecycleStage = st.stage;
            settleTimer.restart();
        }

        function grab() {
            var st = snapshot.steps[snapshot.index];
            var state = {
                name: st.name, screen: st.screen || null, page: win.pageId, stage: win.lifecycleStage, query: win.query, searching: win.searching,
                groups: win.shown.map(function (g) { return { title: g.title, stage: g.stage, rows: g.entries.map(function (e) { return e.key; }) }; }),
                contentHeight: flick.contentHeight, viewHeight: flick.height, contentY: flick.contentY,
                width: win.width, height: win.height,
                lifeMode: win.lifeMode, split: win.splitLife, timelineWidth: timeline.width, timelineHeight: timeline.height,
                timeline: snapshot.timelineReport(),
                clipped: snapshot.clipReport(), compact: win.compact, columns: win.columns, pageWidth: pageBox.width, sideWidth: sidebar.width, sideHeight: sidebar.height,
                values: backend.values, overrides: backend.overrides, hooks: backend.hooks, screens: backend.screens, screenOrder: backend.screenOrder,
                notice: panel.notice, failed: panel.failed, applied: panel.appliedCount,
                lists: Object.keys(win.vocabLists).reduce(function (o, k) {
                    var f = win.vocabLists[k];
                    o[k] = { contentHeight: f.contentHeight, height: f.height, contentY: f.contentY };
                    return o;
                }, {})
            };
            win.contentItem.grabToImage(function (r) {
                r.saveToFile(panel.snapshotDir + "/" + st.name + ".png");
                panel.writeSnapshotFile(st.name + ".json", JSON.stringify(state));
                snapshot.next();
            });
        }
    }
    // the window needs a moment to be exposed before the first frame; each page needs its enter animation to finish
    Timer { id: startTimer; interval: 600; onTriggered: snapshot.next() }
    Timer {
        id: settleTimer
        interval: 450
        onTriggered: {
            var st = snapshot.steps[snapshot.index];
            flick.contentY = Math.max(0, flick.contentHeight - flick.height) * st.scroll;
            grabTimer.restart();
        }
    }
    Timer { id: grabTimer; interval: 250; onTriggered: snapshot.grab() }
}
