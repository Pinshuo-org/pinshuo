import QtQuick

// 托盘状态面板的内容:一张"链路图"。标题区是总体状态(拼说气泡的状态形象、一句摘要、一句说明哪里不对),
// 下面是拼说的真实链路:前端 → Gateway → 拼音、语音 → 各个后端。每一环是一个站点,站点之间的连线跟着状态变色:
// 正常时有光点沿线缓慢流过,不可用时连线断成虚线,未知时是灰色的点线。后端用引擎自己的颜色做卡片,挂在它服务的能力下面,状态和资源占用都在这一张卡里。
// 只依赖 QtQuick,不碰窗口和平台:宿主(今天是 StatusPanel.qml 的 Window,Windows、macOS 以后各自的宿主)给它 `rows`、`level`、
// `summary`,听它的 `settingsRequested`、`closeRequested`。数据格式见 src/overview.rs:rows 是
// [{ text, level, kind, name, state, detail, key, color, caps, hosting, location, usage }](hosting、location 只有后端行有:容器或进程、本地或远程,没声明是"未知";usage 是后端自报的资源占用,排好的一行字,没有就是空;meters 是同一份占用拆成的数字 { cpu, memory, memory_limit, memory_text, disk_text, pids },读不到的项是 null,整个对象为 null 表示没报告),level 是 ok、warn、down、unknown 之一,
// kind 是 frontend、gateway、capability、backend,顺序固定为前端、Gateway、能力、后端。
//
// 状态用文字加色两种方式表示(绿:正常,黄:降级或有后端没运行,红:不可用或连不上,灰:未知),颜色与托盘图标一致,
// 每个站点都写着状态词,色盲用户读文字也一样完整。内容随绑定实时更新,面板开着时状态变了就地刷新。
//
// 后端卡片:每个后端一张卡,状态、托管方式、资源占用、不正常的原因都在这一张里,名字只写一次。第一行是状态点、名字、状态词,右边是"托管 · 位置 · 数据目录 · 进程数",其后是 CPU 和内存。CPU 以单核为 100%,条画到一个核为止、数字照实写;
// 内存有上限时画占上限的比例条,没有上限就只写数字,不画没有依据的条;内存用到上限的 90% 以上时条和文字换成警示色并写"接近上限"。
// 读不到的项整行不画,不写成 0。标题区末尾一行是各后端的合计,并说明有几个后端报告了读数。
//
// 动效只有两处:打开或状态变化时站点依次浮现、形象跳一下并荡开一圈(各一次);开着的时候连线上的光点缓慢流动(`motion` 为假时静止,光点停在固定位置)。
// 宿主在面板不可见时把 `shown` 设为假,动画随之停下。
Rectangle {
    id: view

    property var rows: []
    property string level: "unknown"
    property string summary: ""
    property bool shown: true      // 面板是否可见:不可见时所有动画停下
    property bool motion: true     // 为假时没有任何持续动画(测试快照、以后的"减少动态效果"开关)
    signal settingsRequested()
    signal closeRequested()

    // 调色:拼说工具栏和设置面板的暖纸色。
    readonly property color paper: "#f2f0ea"
    readonly property color card: "#fffdf8"
    readonly property color ink: "#17191d"
    readonly property color mute: "#625f58"
    readonly property color line: "#d9d5c9"
    readonly property color hover: "#dedbd0"
    // 色点和连线用的状态色(与托盘图标一致),文字用同色系的深色版本,在暖纸色上读得清(都在 4.5:1 以上)。
    readonly property var levelColors: ({ ok: "#3fb950", warn: "#e3b341", down: "#f85149", unknown: "#8b949e" })
    readonly property var levelInks: ({ ok: "#1a7f37", warn: "#8a5a00", down: "#c4232d", unknown: "#625f58" })
    readonly property var levelWords: ({ ok: "正常", warn: "降级", down: "不可用", unknown: "未知" })
    function levelColor(name) { return levelColors[name] !== undefined ? levelColors[name] : levelColors.unknown }
    function levelInk(name) { return levelInks[name] !== undefined ? levelInks[name] : levelInks.unknown }
    function levelWord(name) { return levelWords[name] !== undefined ? levelWords[name] : levelWords.unknown }
    function alpha(c, a) { return Qt.rgba(c.r, c.g, c.b, a) }

    readonly property real pad: 14

    // ---- 数据:把扁平的 rows 整理成链路上的站点 ----
    // 站点 = 前端、Gateway、每种能力(挂着它的后端卡片)、没有挂在任何能力下的后端("其他后端")。
    // 一个后端可以服务不止一种能力,就在每个能力下各出现一次。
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
        // 资源占用是后端自己的,不属于哪一种能力:服务两种能力的后端,卡片在两处各画一次,资源只在第一处的卡里画(meterHere),免得读成两份。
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

    // 标题下面那句:哪里不对。全部正常时说一句正常。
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

    // 字节数写成人看的样子,规则和 src/overview.rs 的 format_bytes 一致。
    function formatBytes(bytes) {
        var kib = 1024
        if (bytes >= kib * kib * kib) return (bytes / (kib * kib * kib)).toFixed(1) + " GiB"
        if (bytes >= kib * kib) return Math.round(bytes / (kib * kib)) + " MiB"
        return Math.round(bytes / kib) + " KiB"
    }
    // 各后端的合计:只加读得到的项;reporting 是有读数的后端数,backends 是后端总数。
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
        // 不是每个后端都报告了:合计只是已报告的那几个,另起一行说明。
        var note = (text !== "" && reporting < backends) ? "仅 " + reporting + " / " + backends + " 个后端报告了读数" : ""
        return { text: text, note: note }
    }
    // 内存用到上限的这一成以上算接近上限。
    readonly property real memoryNear: 0.9

    // ---- 动效的时钟 ----
    property real flow: 0.3                     // 光点沿线的位置(0 到 1),所有连线共用一个时钟
    NumberAnimation on flow {
        running: view.motion && view.shown
        from: 0; to: 1; duration: 2800; loops: Animation.Infinite
    }
    property real reveal: 2                     // 打开时站点依次浮现:0 到 2,第 i 个站点在 i*0.12 之后开始、用 0.8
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

    // 给测试:此刻真正画出来的行(文字和色点颜色),以及按钮在面板里的位置。
    // 行从真正画出来的站点和后端卡片里收集,按 rows 的顺序返回(一个后端出现在两个能力下时只算一行)。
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
    // 给测试:两个按钮都能用键盘走到(Tab 停靠点),不只有鼠标区域。
    function tabStops() {
        return { close: closeButton.activeFocusOnTab, settings: settingsButton.activeFocusOnTab }
    }
    readonly property color headerDotColor: levelColor(level)
    // 标题区的形象:四张图在 art/(用 Codex 生成,来历见 art/README.md),经 build.rs 进 Qt 资源。
    // 未知的级别名一律用"未知"那张,和状态色、状态词的退让一致。
    readonly property string artBase: "qrc:/qt/qml/pinshuo/ui/art/"
    readonly property var moodNames: ({ ok: "ok", warn: "warn", down: "down", unknown: "unknown" })
    function moodName(name) { return moodNames[name] !== undefined ? moodNames[name] : moodNames.unknown }
    function moodSource(name) { return artBase + "mood-" + moodName(name) + ".png" }
    // 链路每一环名字前的小插画(同一批 Codex 生成,同一套配色,见 art/README.md)和"打开设置…"按钮上的齿轮。
    // 插画只是点缀:状态仍由色点、状态词和文字表达,所以不亮的状态把插画调淡(down 0.75、unknown 0.5),不靠它传达状态。
    // 不认识的环(没有对应插画)返回空串,名字照常靠左。
    readonly property var glyphNames: ({ frontend: "frontend", gateway: "gateway", other: "backends", pinyin: "pinyin", speech: "speech" })
    function glyphName(kind, key) {
        if (kind === "capability") return glyphNames[key] !== undefined ? glyphNames[key] : ""
        return glyphNames[kind] !== undefined ? glyphNames[kind] : ""
    }
    function glyphSource(kind, key) { var n = glyphName(kind, key); return n === "" ? "" : artBase + "glyph-" + n + ".png" }
    function glyphOpacity(lvl) { return lvl === "down" ? 0.75 : (lvl === "unknown" ? 0.5 : 1) }
    // 给测试:应该有插画的环有几个、真的加载成功的有几个,设置按钮上的齿轮是否加载成功。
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
    readonly property string mood: moodName(level)                       // 给测试:此刻显示的是哪一张
    readonly property bool moodReady: mascot.status === Image.Ready      // 给测试:图真的加载成功了

    // 宽度:面板里现在除了链路,还有每个后端的"托管方式 · 位置"小标签、数据目录和进程数、CPU 与内存条。
    // 原来的 320 像素扣掉内边距和主干缩进后,文字只剩约 220 像素:托管标签折行,"数据 … · N 个进程"被从左边截断,进度条短到看不出差别。
    // 加宽到 440(正文约 340 像素)让这些一行放得下;宿主给出 `maxWidth`(所在屏幕的可用宽度减去边距)时不超过它,
    // 但不窄于 `minWidth`,小屏上内容靠折行和省略号兜底,不会被裁掉。
    readonly property real preferredWidth: 440
    readonly property real minWidth: 300
    property real maxWidth: 0       // 0 表示宿主没有给上限
    width: maxWidth > 0 ? Math.max(minWidth, Math.min(preferredWidth, maxWidth)) : preferredWidth
    height: content.implicitHeight + pad * 2
    radius: 12
    color: paper
    border.width: 1
    border.color: line

    // 站点之间的一段连线。正常和降级:实线,上面有光点流过;不可用:断成虚线;未知:灰色的点线。
    // 内联组件和外面不共用作用域,所以颜色和光点的时钟都从属性传进来。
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
        // 光点:一个很小的亮点,两头渐隐,沿线从上往下走;每条线的相位错开,看起来是连续的水流。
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

    // 一个站点的圆点:状态色的实心圆,中间一点浅色,状态变了颜色渐变过去。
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

        // 标题区:总体状态的形象、摘要、哪里不对、关闭钮。底色是状态色的淡染,状态变了跟着渐变。
        Rectangle {
            id: header
            width: parent.width
            height: Math.max(64, headerText.implicitHeight + 24)
            radius: 10
            color: view.alpha(view.headerDotColor, 0.14)
            Behavior on color { ColorAnimation { duration: 240 } }

            // 总体状态的形象:拼说的气泡(和托盘图标是同一个气泡),按状态换神态,底下垫一个状态色的圆盘,
            // 所以状态仍然是"形象加颜色加文字"三重表达,不只靠颜色。
            Item {
                id: orb
                x: 10
                anchors.verticalCenter: parent.verticalCenter
                width: 72; height: 56
                // 状态变化和面板打开时荡开的一圈(只一次)。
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
                // 形象跳一下:只在状态变化和面板打开时一次,跟荡开的那一圈同时。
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
                    anchors.horizontalCenterOffset: -7        // 垫在气泡的身体下面;声波在右边,不算在中心里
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
                    // 摘要已经把话说完(例如"拼说:Gateway 连不上")时不再重复一遍。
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
                // 键盘:Tab 能走到,回车、空格触发,有焦点环(和设置面板里的控件一样)。Esc 不在这里处理,冒泡给宿主关面板。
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

        // 链路:前端和 Gateway 在主干上,各个能力从 Gateway 分出去,后端挂在能力下面。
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

                // 模型只给个数:状态变了站点原地更新(圆点和后端卡片的颜色渐变过去),不重建。
                Repeater {
                    id: stationList
                    model: view.stations.length
                    delegate: Item {
                        id: station
                        required property int index
                        readonly property var st: view.stations[index] || view.emptyStation
                        readonly property bool isLane: st.kind === "capability" || st.kind === "other"
                        readonly property var next: view.stations[index + 1] || null
                        readonly property real trunkX: 11                                  // 主干的横坐标(站点圆点的中心)
                        readonly property real nodeSize: isLane ? 12 : 14
                        readonly property real nodeCenterX: isLane ? 33 : trunkX
                        readonly property real textX: nodeCenterX + nodeSize / 2 + 10
                        readonly property real nodeCenterY: 16                              // 名字那一行的中线
                        // 给测试和 renderedRows():这一站对应 rows 里的哪一行、整行文字、色点颜色。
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

                        // 主干:从这一行的顶端到圆点是这一环自己的连线,从圆点到底端是通往下一环的连线(颜色是下一环的)。
                        // 能力站点在主干上分叉:竖线仍在 trunkX,一小段横线接到圆点。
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
                            // 名字和状态词。
                            Item {
                                width: parent.width
                                height: 20
                                // 名字前的小插画:纯装饰,不进无障碍树(站点自己的名字和状态已经读出来了)。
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
                            // 原因(有的话)。
                            Text {
                                visible: station.st.detail !== ""
                                width: parent.width
                                text: station.st.detail
                                color: view.mute
                                font.pixelSize: 11
                                wrapMode: Text.WordWrap
                            }
                            // 决策事件导出的缓冲占用(只有 Gateway 一站有;Gateway 没开导出时为空,不画):缓冲、累计、丢弃数和收集服务在不在线。
                            Text {
                                visible: station.st.export !== ""
                                objectName: "exportLine"
                                width: parent.width
                                text: "决策导出:" + station.st.export
                                color: view.mute
                                font.pixelSize: 11
                                wrapMode: Text.WordWrap
                            }
                            // 挂在这个能力下面的后端:一个后端一张卡,状态、托管方式、资源占用、不正常的原因都在这一张里,不再分几处重复写名字。
                            // 第一行:状态点、名字、(不正常时的状态词、内存接近上限)、右边是"托管 · 位置 · 数据目录 · 进程数";
                            // 后面是 CPU、内存条(读得到才画);最后是不正常时的原因。服务两种能力的后端在两处各有一张卡,资源只在第一处。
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
                                        // 资源占用:后端自报的,没报告的整块不画。
                                        readonly property var m: info.meters
                                        readonly property bool showMeters: m !== null && m !== undefined && info.meterHere === true
                                        readonly property bool hasCpu: showMeters && m.cpu !== null && m.cpu !== undefined
                                        readonly property bool hasMemory: showMeters && m.memory !== null && m.memory !== undefined
                                        readonly property bool hasLimit: hasMemory && m.memory_limit > 0
                                        readonly property real memoryRatio: hasLimit ? Math.min(1, m.memory / m.memory_limit) : 0
                                        readonly property bool near: hasLimit && m.memory / m.memory_limit >= view.memoryNear
                                        // 右上角那一串:托管方式和位置(Gateway 没声明就写"未知",不猜),加数据目录和进程数。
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
                                        // 引擎色做底色的淡染;不正常时边框换成状态色。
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
                                                    // 内存用到上限的九成以上:写出来,不只靠颜色。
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
                                            // CPU:以单核为 100%,条画到一个核为止,数字照实写。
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
                                            // 内存:有上限画占上限的比例,没有上限只写数字。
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
                                            // 调用统计:Gateway 量的吞吐、延迟和失败数(含排队),一行字;还没被调用过的后端不画。
                                            Text {
                                                visible: chip.info.meterHere === true && chip.info.traffic !== ""
                                                width: parent.width
                                                text: chip.info.traffic
                                                color: view.mute
                                                font.pixelSize: 10
                                                elide: Text.ElideRight
                                            }
                                            // 不正常时的原因:名字已经在上面,这里只写原因。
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
            activeFocusOnTab: true      // 键盘:Tab 走到,回车、空格打开设置,有焦点环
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
