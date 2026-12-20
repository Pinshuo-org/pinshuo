import QtQuick

// The gallery editor of the settings panel's "images" page (decision 0067, item 7): a grid of the pictures by number, a box to add more, and an editor for the selected one
// (title, number, keywords, delete). It is a self-contained piece: the panel hands it the parsed gallery (`gallery`), the colours (`pal`) and `api`, and it never talks to the bridge itself.
//
//   gallery   {pictures:[{id,number,title,kind,bytes,width,height,uses,file,thumb,keywords:[{text,spec,pinyin,manual}]}], error, unreadable, focus, seq}
//   api    {add(text), paste(), edit(id, field, value), swap(a, b), remove(id)}, each returns {ok, notice, failed}: the bridge calls are synchronous, so the result is known on return.
//
// Only QtQuick is used (no Controls, no Layouts), the same as the rest of the panel. Adding: drop files on the page, type or paste paths, or Ctrl+V with the grid focused
// (in a text box Ctrl+V pastes text, as it should; the "粘贴图片" button reads a picture from the clipboard).
Item {
    id: g
    property var gallery: ({ pictures: [], error: "", unreadable: false, focus: "", seq: 0 })
    property string prefix: "#"
    property bool imagesOn: false
    property var api: null
    // ink, paper, card, well, line, mute, faint, good, bad, live, inkMute, hover (the panel's palette)
    property var pal: ({})

    readonly property var pictures: g.gallery && g.gallery.pictures ? g.gallery.pictures : []
    readonly property bool locked: !!(g.gallery && g.gallery.unreadable)
    property string filterText: ""
    property string sortKey: "number"
    property string selectedId: ""
    property bool confirmDelete: false
    property var conflict: null      // {number, ownerId, ownerNumber, ownerTitle}: the number asked for belongs to another picture
    property string message: ""
    property bool messageBad: false
    property bool dragging: false
    property int lastSeq: -1
    property string syncedId: ""
    property string syncedTitle: ""
    property int syncedNumber: -1

    readonly property var view: g.arrange(g.pictures, g.filterText, g.sortKey)
    readonly property var selected: g.findPicture(g.selectedId)

    implicitHeight: body.implicitHeight
    activeFocusOnTab: false

    // ---- pure helpers ----
    function findPicture(id) {
        for (var i = 0; i < g.pictures.length; i++)
            if (g.pictures[i].id === id) return g.pictures[i];
        return null;
    }
    function ownerOf(number, exceptId) {
        for (var i = 0; i < g.pictures.length; i++)
            if (g.pictures[i].number === number && g.pictures[i].id !== exceptId) return g.pictures[i];
        return null;
    }
    function haystack(p) {
        var parts = [String(p.number), g.prefix + p.number, p.title];
        for (var i = 0; i < p.keywords.length; i++) parts.push(p.keywords[i].text, p.keywords[i].pinyin, p.keywords[i].spec);
        return parts.join(" ").toLowerCase();
    }
    function arrange(list, f, key) {
        var needle = String(f).trim().toLowerCase();
        var out = list.filter(function (p) { return needle === "" || g.haystack(p).indexOf(needle) >= 0; });
        if (key === "recent") out.sort(function (a, b) { return b.created - a.created || a.number - b.number; });
        else if (key === "uses") out.sort(function (a, b) { return b.uses - a.uses || a.number - b.number; });
        return out;
    }
    function fileUrl(path) {
        var p = String(path).replace(/\\/g, "/");
        p = encodeURI(p).replace(/#/g, "%23").replace(/\?/g, "%3F");
        return p.charAt(0) === "/" ? "file://" + p : "file:///" + p;
    }
    function fmtBytes(n) {
        if (n >= 1048576) return (n / 1048576).toFixed(1) + " MB";
        if (n >= 1024) return Math.round(n / 1024) + " KB";
        return n + " B";
    }
    // the first two keywords of a picture, for the grid
    function keywordLine(p) {
        var out = [];
        for (var i = 0; i < p.keywords.length && i < 2; i++) out.push(p.keywords[i].text);
        return out.join(" · ") + (p.keywords.length > 2 ? " …" : "");
    }
    function keywordSpecs(p) {
        var out = [];
        for (var i = 0; i < p.keywords.length; i++) out.push(p.keywords[i].spec);
        return out;
    }

    // ---- state ----
    function select(id) {
        if (g.selectedId !== id) { g.confirmDelete = false; g.conflict = null; }
        g.selectedId = id;
    }
    function report(res) {
        if (!res) return;
        var text = res.notice || "";
        g.message = (!res.failed && text === "已保存") ? "" : text;
        g.messageBad = !!res.failed;
        if (g.message !== "") messageTimer.restart();
    }
    // Keeps the two text boxes in step with the selected picture without overwriting what is being typed: only when another picture is selected or its stored value changed.
    function sync() {
        var p = g.selected;
        if (!p) { g.syncedId = ""; return; }
        if (g.selectedId !== g.syncedId || p.title !== g.syncedTitle) { titleInput.text = p.title; g.syncedTitle = p.title; }
        if (g.selectedId !== g.syncedId || p.number !== g.syncedNumber) { numberInput.text = String(p.number); g.syncedNumber = p.number; g.conflict = null; }
        g.syncedId = g.selectedId;
    }
    onSelectedChanged: g.sync()
    // Nothing selected but something to select (the picture went away, here or through the command line; or the first ones just arrived): the first in view.
    // Done a moment later: these handlers run inside the evaluation of the bindings they would change (a binding loop on `selected` otherwise).
    function ensureSelection() {
        if (!g.selected) {
            g.confirmDelete = false; g.conflict = null;
            g.selectedId = g.view.length > 0 ? g.view[0].id : "";
        }
    }
    function showPicture(id) {
        g.filterText = "";
        filterBox.text = "";
        g.select(id);
        focusKeywords.restart();
    }
    onPicturesChanged: Qt.callLater(g.ensureSelection)
    onGalleryChanged: {
        if (g.gallery && g.gallery.seq !== g.lastSeq) {
            g.lastSeq = g.gallery.seq;
            // a result named a picture (just added, or the existing one a duplicate points to): show and select it, then let the person type its keywords
            if (g.gallery.focus) Qt.callLater(g.showPicture, g.gallery.focus);
        }
    }
    Component.onCompleted: {
        g.lastSeq = g.gallery ? g.gallery.seq : 0;
        if (g.selectedId === "" && g.view.length > 0) g.selectedId = g.view[0].id;
        g.sync();
    }
    Timer { id: messageTimer; interval: 9000; onTriggered: g.message = "" }
    Timer { id: focusKeywords; interval: 30; onTriggered: if (g.selected && !g.locked) kwInput.focusInput() }

    // ---- actions ----
    function addPaths() {
        if (g.locked || !g.api) return;
        var res = g.api.add(pathInput.text);
        g.report(res);
        if (res.ok) pathInput.text = "";
    }
    function pasteImage() {
        if (g.locked || !g.api) return;
        g.report(g.api.paste());
    }
    function commitTitle() {
        var p = g.selected;
        if (!p || g.locked || titleInput.text === p.title) return;
        g.report(g.api.edit(p.id, "title", titleInput.text));
    }
    function commitNumber() {
        var p = g.selected;
        if (!p || g.locked) return;
        var text = numberInput.text.trim().replace(/^[#@\/\\~]/, "");
        var n = /^[0-9]+$/.test(text) ? parseInt(text, 10) : -1;
        if (n === p.number) { g.conflict = null; return; }
        var owner = n > 0 ? g.ownerOf(n, p.id) : null;
        if (owner) {
            // do not write: say whose it is and offer the swap
            g.conflict = { number: n, ownerId: owner.id, ownerNumber: owner.number, ownerTitle: owner.title };
            return;
        }
        g.conflict = null;
        var res = g.api.edit(p.id, "number", numberInput.text);
        g.report(res);
        if (!res.ok) numberInput.focusInput();
    }
    function swapWithOwner() {
        var p = g.selected;
        if (!p || !g.conflict) return;
        var res = g.api.swap(p.id, g.conflict.ownerId);
        g.report(res);
        if (res.ok) g.conflict = null;
    }
    function addKeywords(text) {
        var p = g.selected;
        var words = String(text).split(/[\s,，、;；]+/).filter(function (w) { return w !== ""; });
        if (!p || g.locked || words.length === 0) return;
        var res = g.api.edit(p.id, "keywords", JSON.stringify(g.keywordSpecs(p).concat(words)));
        g.report(res);
        if (res.ok) kwInput.text = "";
    }
    function removeKeyword(spec) {
        var p = g.selected;
        if (!p || g.locked) return;
        var specs = g.keywordSpecs(p).filter(function (s) { return s !== spec; });
        g.report(g.api.edit(p.id, "keywords", JSON.stringify(specs)));
    }
    function deleteSelected() {
        var p = g.selected;
        if (!p || g.locked) return;
        // after the delete, select the picture that was next in view (or the one before it)
        var next = "";
        for (var i = 0; i < g.view.length; i++) {
            if (g.view[i].id === p.id) { next = i + 1 < g.view.length ? g.view[i + 1].id : (i > 0 ? g.view[i - 1].id : ""); break; }
        }
        g.confirmDelete = false;
        var res = g.api.remove(p.id);
        g.report(res);
        if (res.ok) g.selectedId = next;
    }

    Keys.onPressed: function (event) {
        // reached only when no text box took the key: the grid or a button has focus
        if (event.matches(StandardKey.Paste)) { g.pasteImage(); event.accepted = true; }
    }

    // ---- small parts. They receive the palette as a property, like the panel's other inline components. ----
    component Btn: Rectangle {
        id: b
        property string text: ""
        property var pal: ({})
        property bool primary: false
        property bool danger: false
        property bool active: true
        signal clicked()
        implicitWidth: btnLabel.implicitWidth + 26
        height: 32
        radius: 8
        opacity: b.active ? 1 : 0.45
        color: b.primary ? b.pal.ink : (btnMouse.containsMouse && b.active ? b.pal.line : b.pal.well)
        border.width: b.activeFocus ? 2 : (b.danger ? 1 : 0)
        border.color: b.activeFocus ? b.pal.ink : b.pal.bad
        activeFocusOnTab: b.active
        Accessible.role: Accessible.Button
        Accessible.name: b.text
        Keys.onReturnPressed: if (b.active) b.clicked()
        Keys.onSpacePressed: if (b.active) b.clicked()
        Text {
            id: btnLabel
            anchors.centerIn: parent
            text: b.text
            font.pixelSize: 13
            color: b.primary ? b.pal.paper : (b.danger ? b.pal.bad : b.pal.ink)
        }
        MouseArea {
            id: btnMouse
            anchors.fill: parent
            hoverEnabled: true
            cursorShape: b.active ? Qt.PointingHandCursor : Qt.ArrowCursor
            onClicked: if (b.active) { b.forceActiveFocus(); b.clicked(); }
        }
    }

    component Field: Rectangle {
        id: f
        property alias text: input.text
        property string hint: ""
        property string label: ""
        property var pal: ({})
        property bool numeric: false
        readonly property bool editing: input.activeFocus
        signal submitted()
        signal finished()
        function focusInput() { input.forceActiveFocus(); input.selectAll(); }
        height: 34
        radius: 8
        color: f.pal.paper
        border.width: input.activeFocus ? 2 : 1
        border.color: input.activeFocus ? f.pal.ink : f.pal.line
        TextInput {
            id: input
            anchors.fill: parent
            anchors.leftMargin: 10
            anchors.rightMargin: 10
            verticalAlignment: TextInput.AlignVCenter
            color: f.pal.ink
            font.pixelSize: 14
            clip: true
            selectByMouse: true
            selectionColor: f.pal.ink
            selectedTextColor: f.pal.paper
            inputMethodHints: f.numeric ? Qt.ImhDigitsOnly : Qt.ImhNone
            onAccepted: f.submitted()
            onActiveFocusChanged: if (!input.activeFocus) f.finished()
            Accessible.role: Accessible.EditableText
            Accessible.name: f.label
            Text {
                anchors.verticalCenter: parent.verticalCenter
                visible: input.text === "" && !input.inputMethodComposing
                text: f.hint
                color: f.pal.mute
                font: input.font
                elide: Text.ElideRight
                width: parent.width
            }
        }
    }

    // ---- layout ----
    DropArea {
        id: drop
        anchors.fill: parent
        keys: ["text/uri-list", "text/plain"]
        onEntered: function (drag) { if (!g.locked) g.dragging = true; }
        onExited: g.dragging = false
        onDropped: function (event) {
            g.dragging = false;
            if (g.locked || !g.api) return;
            var text = "";
            if (event.hasUrls) {
                var list = [];
                for (var i = 0; i < event.urls.length; i++) list.push(String(event.urls[i]));
                text = list.join("\n");
            } else if (event.hasText) text = event.text;
            if (text !== "") g.report(g.api.add(text));
        }
    }

    Column {
        id: body
        width: g.width
        spacing: 12

        // why the gallery cannot be used or does nothing yet
        Rectangle {
            visible: !!(g.gallery && g.gallery.error)
            width: body.width
            height: errText.implicitHeight + 20
            radius: 8
            color: g.pal.well
            border.width: 1
            border.color: g.pal.bad
            Text {
                id: errText
                x: 12; y: 10
                width: parent.width - 24
                text: g.gallery ? g.gallery.error : ""
                color: g.pal.ink
                font.pixelSize: 13
                wrapMode: Text.Wrap
                Accessible.role: Accessible.StaticText
            }
        }
        Rectangle {
            visible: !g.imagesOn && !g.locked
            width: body.width
            height: offText.implicitHeight + 20
            radius: 8
            color: g.pal.well
            Text {
                id: offText
                x: 12; y: 10
                width: parent.width - 24
                text: "「打拼音时出图」还关着：图库照样能整理，输入时不会读它，也不会出图。"
                color: g.pal.mute
                font.pixelSize: 13
                wrapMode: Text.Wrap
            }
        }

        // add pictures: a path box (several paths: one per line is not possible in one line, so separate them with spaces), and the clipboard
        Row {
            id: addRow
            width: body.width
            spacing: 8
            readonly property real avail: body.width - addBtn.width - pasteBtn.width - addRow.spacing * 2
            Field {
                id: pathInput
                width: Math.max(120, addRow.avail)
                pal: g.pal
                hint: "图片路径，或把文件拖到这一页"
                label: "添加图片：路径"
                onSubmitted: g.addPaths()
            }
            Btn { id: addBtn; pal: g.pal; text: "添加"; primary: true; active: !g.locked && pathInput.text.trim() !== ""; onClicked: g.addPaths() }
            Btn { id: pasteBtn; pal: g.pal; text: "粘贴图片"; active: !g.locked; onClicked: g.pasteImage() }
        }

        Text {
            visible: g.message !== ""
            width: body.width
            text: g.message
            color: g.messageBad ? g.pal.bad : g.pal.mute
            font.pixelSize: 13
            wrapMode: Text.Wrap
            Accessible.role: Accessible.StaticText
            Accessible.name: g.message
        }

        // filter and sort
        Row {
            visible: g.pictures.length > 0
            width: body.width
            spacing: 8
            Field {
                id: filterBox
                width: Math.max(120, body.width - sortRow.width - countText.width - 16 - 8)
                pal: g.pal
                hint: "按号码、标题、关键词或拼音筛选"
                label: "筛选图片"
                Binding { target: g; property: "filterText"; value: filterBox.text }
            }
            Row {
                id: sortRow
                spacing: 4
                anchors.verticalCenter: parent.verticalCenter
                Repeater {
                    model: [{ k: "number", t: "号码" }, { k: "recent", t: "最近" }, { k: "uses", t: "常用" }]
                    delegate: Rectangle {
                        id: chip
                        required property var modelData
                        readonly property bool on: g.sortKey === chip.modelData.k
                        width: chipText.implicitWidth + 20
                        height: 28
                        radius: 14
                        color: chip.on ? g.pal.ink : g.pal.well
                        Accessible.role: Accessible.RadioButton
                        Accessible.name: "排序：" + chip.modelData.t
                        Accessible.checked: chip.on
                        Text { id: chipText; anchors.centerIn: parent; text: chip.modelData.t; font.pixelSize: 13; color: chip.on ? g.pal.paper : g.pal.ink }
                        MouseArea { anchors.fill: parent; cursorShape: Qt.PointingHandCursor; onClicked: g.sortKey = chip.modelData.k }
                    }
                }
            }
            Text {
                id: countText
                anchors.verticalCenter: parent.verticalCenter
                text: g.view.length === g.pictures.length ? g.pictures.length + " 张" : g.view.length + " / " + g.pictures.length + " 张"
                color: g.pal.mute
                font.pixelSize: 13
            }
        }

        // empty
        Rectangle {
            visible: g.pictures.length === 0 && !g.locked
            width: body.width
            height: 120
            radius: 10
            color: g.pal.paper
            border.width: 1
            border.color: g.dragging ? g.pal.ink : g.pal.line
            Column {
                anchors.centerIn: parent
                width: parent.width - 40
                spacing: 6
                Text { width: parent.width; horizontalAlignment: Text.AlignHCenter; text: "图库里还没有图片"; color: g.pal.ink; font.pixelSize: 15; font.weight: Font.Medium }
                Text {
                    width: parent.width
                    horizontalAlignment: Text.AlignHCenter
                    wrapMode: Text.Wrap
                    text: "把 PNG、JPEG、WebP 或 GIF 文件拖到这一页，在上面输入路径，或复制一张图后点「粘贴图片」。单张不超过 8 MB。"
                    color: g.pal.mute
                    font.pixelSize: 13
                }
            }
        }
        Text {
            visible: g.pictures.length > 0 && g.view.length === 0
            width: body.width
            text: "没有符合筛选的图片。"
            color: g.pal.mute
            font.pixelSize: 13
        }

        // the grid: virtualised, scrolls inside its own box so a big gallery does not make the page endless
        Rectangle {
            visible: g.view.length > 0
            width: body.width
            height: Math.min(grid.contentHeight, grid.cellHeight * 3) + 12
            radius: 10
            color: g.pal.card
            border.width: 1
            border.color: g.dragging ? g.pal.ink : g.pal.line
            clip: true
            GridView {
                id: grid
                x: 6; y: 6
                width: parent.width - 12
                height: parent.height - 12
                readonly property int perRow: Math.max(2, Math.floor(width / 124))
                cellWidth: Math.floor(width / grid.perRow)
                cellHeight: grid.cellWidth + 34
                model: g.view
                clip: true
                boundsBehavior: Flickable.StopAtBounds
                keyNavigationEnabled: true
                activeFocusOnTab: true
                focus: false
                Accessible.role: Accessible.List
                Accessible.name: "图库图片"
                onCurrentIndexChanged: if (grid.activeFocus && grid.currentIndex >= 0 && grid.currentIndex < g.view.length) g.select(g.view[grid.currentIndex].id)
                Keys.onDeletePressed: if (g.selected) g.confirmDelete = true
                Keys.onReturnPressed: if (g.selected) titleInput.focusInput()
                // let a wheel turn scroll the page when this box has nowhere left to go
                WheelHandler {
                    target: null
                    onWheel: function (event) {
                        var maxY = Math.max(0, grid.contentHeight - grid.height);
                        var dy = event.pixelDelta.y !== 0 ? event.pixelDelta.y : event.angleDelta.y * 1.8;
                        if (maxY <= 0 || (dy > 0 && grid.contentY <= 0) || (dy < 0 && grid.contentY >= maxY)) { event.accepted = false; return; }
                        grid.contentY = Math.max(0, Math.min(maxY, grid.contentY - dy));
                        event.accepted = true;
                    }
                }
                delegate: Item {
                    id: cell
                    required property var modelData
                    required property int index
                    readonly property bool sel: cell.modelData.id === g.selectedId
                    width: grid.cellWidth
                    height: grid.cellHeight
                    Accessible.role: Accessible.ListItem
                    Accessible.name: g.prefix + cell.modelData.number + " " + cell.modelData.title
                    Accessible.selected: cell.sel
                    Rectangle {
                        anchors.fill: parent
                        anchors.margins: 4
                        radius: 9
                        color: cell.sel ? g.pal.well : g.pal.paper
                        border.width: cell.sel ? 2 : 1
                        border.color: cell.sel ? g.pal.ink : g.pal.line
                        Item {
                            id: thumbBox
                            x: 6; y: 6
                            width: parent.width - 12
                            height: parent.width - 12
                            Image {
                                anchors.fill: parent
                                source: g.fileUrl(cell.modelData.thumb)
                                sourceSize: Qt.size(256, 256)
                                fillMode: Image.PreserveAspectFit
                                asynchronous: true
                                smooth: true
                            }
                            Rectangle {
                                x: 0; y: 0
                                width: badge.implicitWidth + 12
                                height: 20
                                radius: 10
                                color: g.pal.ink
                                Text { id: badge; anchors.centerIn: parent; text: g.prefix + cell.modelData.number; color: g.pal.paper; font.pixelSize: 12; font.weight: Font.Medium }
                            }
                        }
                        Text {
                            x: 8
                            y: thumbBox.y + thumbBox.height + 4
                            width: parent.width - 16
                            text: cell.modelData.title !== "" ? cell.modelData.title : (cell.modelData.keywords.length > 0 ? cell.modelData.keywords[0].text : "（没有标题）")
                            color: cell.modelData.title !== "" || cell.modelData.keywords.length > 0 ? g.pal.ink : g.pal.mute
                            font.pixelSize: 13
                            elide: Text.ElideRight
                        }
                        Text {
                            x: 8
                            y: thumbBox.y + thumbBox.height + 20
                            width: parent.width - 16
                            text: cell.modelData.keywords.length === 0 ? "没有关键词" : g.keywordLine(cell.modelData)
                            color: g.pal.mute
                            font.pixelSize: 12
                            elide: Text.ElideRight
                        }
                    }
                    MouseArea {
                        anchors.fill: parent
                        cursorShape: Qt.PointingHandCursor
                        onClicked: { grid.forceActiveFocus(); grid.currentIndex = cell.index; g.select(cell.modelData.id); }
                    }
                }
            }
        }

        // the selected picture
        Rectangle {
            id: editor
            visible: g.selected !== null
            width: body.width
            height: editBody.implicitHeight + 28
            radius: 10
            color: g.pal.paper
            border.width: 1
            border.color: g.pal.line
            // a Flow, so that on a narrow page the fields wrap under the picture instead of running off the edge
            Flow {
                id: editBody
                x: 14; y: 14
                width: parent.width - 28
                spacing: 16
                readonly property bool stacked: width < 520
                Column {
                    width: editBody.stacked ? editBody.width : 172
                    spacing: 6
                    Rectangle {
                        width: 172; height: 172
                        radius: 8
                        color: g.pal.well
                        AnimatedImage {
                            anchors.fill: parent
                            anchors.margins: 4
                            source: g.selected ? g.fileUrl(g.selected.file) : ""
                            sourceSize: Qt.size(512, 512)
                            fillMode: Image.PreserveAspectFit
                            asynchronous: true
                            smooth: true
                            Accessible.role: Accessible.Graphic
                            Accessible.name: g.selected ? "图片 " + g.prefix + g.selected.number : ""
                        }
                    }
                    Text {
                        width: 172
                        text: g.selected ? g.selected.width + "×" + g.selected.height + " · " + String(g.selected.kind).toUpperCase() + " · " + g.fmtBytes(g.selected.bytes) : ""
                        color: g.pal.mute
                        font.pixelSize: 12
                    }
                    Text {
                        width: 172
                        text: g.selected ? (g.selected.uses > 0 ? "上屏过 " + g.selected.uses + " 次" : "还没上屏过") : ""
                        color: g.pal.mute
                        font.pixelSize: 12
                    }
                }
                Column {
                    id: fields
                    width: editBody.stacked ? editBody.width : editBody.width - 172 - editBody.spacing
                    spacing: 10

                    Text { text: "标题"; color: g.pal.mute; font.pixelSize: 12 }
                    Field {
                        id: titleInput
                        width: fields.width
                        pal: g.pal
                        hint: "给它起个名字，方便在这里找；上屏时不用"
                        label: "标题"
                        onSubmitted: g.commitTitle()
                        onFinished: g.commitTitle()
                    }

                    Text { text: "号码（输入 " + g.prefix + " 加号码出这张图，号码固定不变）"; color: g.pal.mute; font.pixelSize: 12; width: fields.width; wrapMode: Text.Wrap }
                    Row {
                        spacing: 8
                        Field {
                            id: numberInput
                            width: 96
                            pal: g.pal
                            numeric: true
                            hint: "1–9999"
                            label: "号码"
                            onSubmitted: g.commitNumber()
                            onFinished: g.commitNumber()
                        }
                        Text {
                            visible: !g.conflict
                            anchors.verticalCenter: parent.verticalCenter
                            text: g.selected ? "现在是 " + g.prefix + g.selected.number : ""
                            color: g.pal.mute
                            font.pixelSize: 13
                        }
                    }
                    Rectangle {
                        visible: g.conflict !== null
                        width: fields.width
                        height: conflictCol.implicitHeight + 16
                        radius: 8
                        color: g.pal.well
                        border.width: 1
                        border.color: g.pal.bad
                        Column {
                            id: conflictCol
                            x: 10; y: 8
                            width: parent.width - 20
                            spacing: 6
                            Text {
                                width: parent.width
                                wrapMode: Text.Wrap
                                text: g.conflict ? g.prefix + g.conflict.number + " 已经是" + (g.conflict.ownerTitle !== "" ? "「" + g.conflict.ownerTitle + "」" : "另一张图") + "的号码。互换，它就改用 " + (g.selected ? g.prefix + g.selected.number : "") + "。" : ""
                                color: g.pal.ink
                                font.pixelSize: 13
                                Accessible.role: Accessible.StaticText
                            }
                            Row {
                                spacing: 8
                                Btn { pal: g.pal; text: "互换号码"; primary: true; onClicked: g.swapWithOwner() }
                                Btn { pal: g.pal; text: "不改了"; onClicked: { g.conflict = null; numberInput.text = g.selected ? String(g.selected.number) : ""; } }
                            }
                        }
                    }

                    Text { text: "关键词（打这些字或它们的拼音，都能出这张图）"; color: g.pal.mute; font.pixelSize: 12; width: fields.width; wrapMode: Text.Wrap }
                    Flow {
                        id: tags
                        width: fields.width
                        spacing: 6
                        Repeater {
                            model: g.selected ? g.selected.keywords : []
                            delegate: Rectangle {
                                id: tag
                                required property var modelData
                                height: 28
                                radius: 14
                                width: tagRow.width + 20
                                color: g.pal.well
                                Accessible.role: Accessible.ListItem
                                Accessible.name: tag.modelData.text + (tag.modelData.pinyin !== "" ? "，拼音 " + tag.modelData.pinyin : "")
                                Row {
                                    id: tagRow
                                    x: 10
                                    anchors.verticalCenter: parent.verticalCenter
                                    spacing: 5
                                    Text { text: tag.modelData.text; color: g.pal.ink; font.pixelSize: 13; anchors.verticalCenter: parent.verticalCenter }
                                    Text {
                                        visible: tag.modelData.pinyin !== ""
                                        text: tag.modelData.pinyin
                                        color: g.pal.mute
                                        font.pixelSize: 12
                                        anchors.verticalCenter: parent.verticalCenter
                                    }
                                    Item {
                                        width: 18; height: 18
                                        anchors.verticalCenter: parent.verticalCenter
                                        Accessible.role: Accessible.Button
                                        Accessible.name: "删除关键词 " + tag.modelData.text
                                        Rectangle { anchors.centerIn: parent; width: 9; height: 1.5; rotation: 45; color: g.pal.mute }
                                        Rectangle { anchors.centerIn: parent; width: 9; height: 1.5; rotation: -45; color: g.pal.mute }
                                        MouseArea { anchors.fill: parent; anchors.margins: -3; cursorShape: Qt.PointingHandCursor; onClicked: g.removeKeyword(tag.modelData.spec) }
                                    }
                                }
                            }
                        }
                    }
                    Text {
                        visible: !!g.selected && g.selected.keywords.length === 0
                        width: fields.width
                        text: "还没有关键词。"
                        color: g.pal.mute
                        font.pixelSize: 13
                    }
                    Field {
                        id: kwInput
                        width: fields.width
                        pal: g.pal
                        hint: "加关键词，回车添加；几个词用空格或逗号隔开"
                        label: "添加关键词"
                        onSubmitted: g.addKeywords(kwInput.text)
                    }
                    Text {
                        width: fields.width
                        wrapMode: Text.Wrap
                        text: "读音不对时在词后写 =拼音，如 女=nv，多种读法用斜杠隔开。拼音首字母要打两个以上，且整个词都要对上。"
                        color: g.pal.mute
                        font.pixelSize: 12
                    }

                    Row {
                        spacing: 8
                        Btn { visible: !g.confirmDelete; pal: g.pal; text: "删除这张图"; danger: true; active: !g.locked; onClicked: g.confirmDelete = true }
                        Text {
                            visible: g.confirmDelete
                            anchors.verticalCenter: parent.verticalCenter
                            text: g.selected ? "删除 " + g.prefix + g.selected.number + "？图片文件也会删掉。" : ""
                            color: g.pal.ink
                            font.pixelSize: 13
                        }
                        Btn { visible: g.confirmDelete; pal: g.pal; text: "确认删除"; danger: true; primary: false; onClicked: g.deleteSelected() }
                        Btn { visible: g.confirmDelete; pal: g.pal; text: "取消"; onClicked: g.confirmDelete = false }
                    }
                }
            }
        }
    }

    // while files are over the page
    Rectangle {
        visible: g.dragging
        anchors.fill: parent
        radius: 10
        color: "transparent"
        border.width: 2
        border.color: g.pal.ink
        z: 5
        Rectangle { anchors.fill: parent; radius: 10; color: g.pal.ink; opacity: 0.06 }
        Text { anchors.centerIn: parent; text: "松手，把图片加进图库"; color: g.pal.ink; font.pixelSize: 16; font.weight: Font.Medium }
    }
}
