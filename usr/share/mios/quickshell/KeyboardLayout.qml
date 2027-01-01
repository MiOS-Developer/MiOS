// AI-hint: Dock and Cage login share this local-only MiOS keyboard and contact tracking.
// Callers own all input routing. This component has no IPC or compositor dependency.
// AI-related: VirtualKeyboard.qml, ../greeter/LoginKeyboard.qml, tests/test-greeter.py
pragma ComponentBehavior: Bound
import QtQuick

Item {
    id: keyboardRoot
    property Theme theme: Theme {}
    property bool loginOnly: false
    activeFocusOnTab: loginOnly
    // The highlight starts on the first letter (q) every time the keyboard opens: a highlight left on Enter made the
    // first Cross press submit the field (PS5, Dec 22).
    readonly property int homeRow: 2
    property int cursorRow: homeRow
    property int cursorCol: 0
    // A controller drives the highlight without keyboard focus (the text field keeps it): navigate()/activateFocused().
    property bool navActive: false
    signal character(string value, string xkbKey)
    signal special(string xkbKey, string fallbackChar)
    signal backspace()
    signal enterRequested()
    signal exitFocus(int direction)
    property bool micAvailable: false
    property string micState: ""
    property string micText: ""
    property string micSource: ""
    property int micCount: 0
    signal micAction(string action)
    readonly property bool micOpen: !loginOnly && micAvailable && !!micState
    onMicOpenChanged: {
        if (micOpen) { cursorRow = 0; cursorCol = 0 }
        else home()
    }

    function visibleRows() {
        const rows = []
        for (let i = 0; i < layoutCol.children.length; i++) {
            const row = layoutCol.children[i]
            if (!row || !row.visible) continue
            const btns = rowKeys(row)
            if (btns.length > 0) rows.push(btns)
        }
        return rows
    }
    function rowKeys(row) {
        const out = []
        if (!row || !row.children) return out
        for (let i = 0; i < row.children.length; i++) {
            const k = row.children[i]
            if (k && typeof k.flex === "number" && k.visible && k.key) out.push(k)
        }
        return out
    }
    function rowButtons(rowIdx) {
        const rows = visibleRows()
        if (rows.length === 0) return []
        const r = Math.max(0, Math.min(rowIdx, rows.length - 1))
        return rows[r]
    }
    readonly property var focusedButton: {
        void(symbolsActive)
        void(compact)
        if (!activeFocus && !navActive) return null
        const btns = rowButtons(cursorRow)
        if (btns.length === 0) return null
        const c = Math.max(0, Math.min(cursorCol, btns.length - 1))
        return btns[c]
    }
    function home() {
        cursorRow = homeRow
        cursorCol = 0
    }
    function enterFocus(fromBottom) {
        const rows = visibleRows()
        if (rows.length === 0) return
        cursorRow = fromBottom ? rows.length - 1 : Math.min(homeRow, rows.length - 1)
        const btns = rows[cursorRow]
        cursorCol = Math.max(0, Math.min(cursorCol, btns.length - 1))
        keyboardRoot.forceActiveFocus()
    }
    onNavActiveChanged: if (navActive) home()
    function moveHorizontal(delta) {
        const btns = rowButtons(cursorRow)
        if (btns.length === 0) return
        const c = Math.max(0, Math.min(cursorCol, btns.length - 1))
        cursorCol = (btns.length + c + delta) % btns.length
    }
    function moveVertical(delta) {
        const rows = visibleRows()
        if (rows.length === 0) return
        const curRowIdx = Math.max(0, Math.min(cursorRow, rows.length - 1))
        const nextRowIdx = curRowIdx + delta
        if (nextRowIdx < 0) { exitFocus(-1); return }
        if (nextRowIdx >= rows.length) { exitFocus(1); return }
        const curBtns = rows[curRowIdx]
        const curBtn = curBtns[Math.max(0, Math.min(cursorCol, curBtns.length - 1))]
        const targetCenter = curBtn ? (curBtn.x + curBtn.width / 2) : width / 2
        const nextBtns = rows[nextRowIdx]
        let bestIdx = 0
        let bestDist = Infinity
        for (let i = 0; i < nextBtns.length; i++) {
            const b = nextBtns[i]
            const d = Math.abs((b.x + b.width / 2) - targetCenter)
            if (d < bestDist) { bestDist = d; bestIdx = i }
        }
        cursorRow = nextRowIdx
        cursorCol = bestIdx
    }

    // Controller navigation without focus: the edges hold (nothing leaves the keyboard), Left/Right wrap in a row.
    function navigate(dir) {
        const rows = visibleRows()
        if (rows.length === 0) return
        if (cursorRow >= rows.length) cursorRow = rows.length - 1
        if (dir === "left") moveHorizontal(-1)
        else if (dir === "right") moveHorizontal(1)
        else if (dir === "up" && cursorRow > 0) moveVertical(-1)
        else if (dir === "down" && cursorRow < rows.length - 1) moveVertical(1)
    }
    function activateFocused() {
        const b = focusedButton
        if (b) b.clicked()
    }

    Keys.onPressed: event => {
        if (!loginOnly || !enabled) return
        switch (event.key) {
        case Qt.Key_Left: if (navActive) navigate("left"); else moveHorizontal(-1); event.accepted = true; break
        case Qt.Key_Right: if (navActive) navigate("right"); else moveHorizontal(1); event.accepted = true; break
        case Qt.Key_Up: if (navActive) navigate("up"); else moveVertical(-1); event.accepted = true; break
        case Qt.Key_Down: if (navActive) navigate("down"); else moveVertical(1); event.accepted = true; break
        case Qt.Key_Return:
        case Qt.Key_Enter:
            activateFocused()
            event.accepted = true
            break
        case Qt.Key_Space:
            keyboardRoot.character(" ", "space")
            event.accepted = true
            break
        case Qt.Key_Backspace:
            keyboardRoot.backspace()
            event.accepted = true
            break
        case Qt.Key_Escape:
            exitFocus(-1)
            event.accepted = true
            break
        }
    }

    // Modifier states
    property bool shiftActive: false
    property bool capsActive: false
    property bool ctrlActive: false
    property bool altActive: false
    property bool superActive: false
    property bool symbolsActive: false

    readonly property bool isUpper: shiftActive || capsActive
    // Shifted labels on the number row and punctuation keys. The symbol layer shows them unshifted, so a key never
    // repeats a symbol that layer already shows.
    readonly property bool shiftLabels: shiftActive && !symbolsActive
    // Keep ten letters across a phone. The wide layout also includes Tab,
    // brackets, punctuation and both sets of modifiers.
    readonly property bool compact: width < 15 * theme.appIcon + 14 * Glass.inset
    readonly property real gap: compact || height < 5 * theme.appIcon ? Math.max(1, Glass.inset / 2) : Glass.inset

    implicitWidth: parent ? parent.width : 800 // design-exempt: width fallback

    GlassSurface {
        id: bgSurface
        anchors.fill: parent
        radius: Glass.cornerFor(height)
        color: keyboardRoot.theme.withAlpha(keyboardRoot.theme.bg, keyboardRoot.theme.panelOpacity)
        specular: keyboardRoot.loginOnly
        contourLight: !keyboardRoot.loginOnly
    }

    Column {
        id: layoutCol
        anchors.fill: parent
        anchors.margins: Glass.inset
        spacing: keyboardRoot.gap

        readonly property real availHeight: keyboardRoot.height - 2 * Glass.inset
        readonly property real rowHeight: Math.max(1, (availHeight - 5 * spacing) / 6)

        // Replace the top row while dictating. All actions use the ordinary
        // touch release and controller highlight, with no keyboard focus grab.
        Row {
            visible: keyboardRoot.micOpen
            width: parent.width
            height: layoutCol.rowHeight
            spacing: keyboardRoot.gap
            KeyButton {
                readonly property string action: ["starting", "recording"].includes(keyboardRoot.micState) ? "stop" : ""
                key: "mic_" + action
                text: action ? "● Stop" : "…"
                active: action === "stop"
                flex: 1.6
                onClicked: if (action) keyboardRoot.micAction(action)
            }
            KeyButton {
                key: "mic_source"
                flex: 6
                text: keyboardRoot.micState === "starting" ? "Starting · " + keyboardRoot.micText
                    : keyboardRoot.micState === "recording" ? "Listening · " + (keyboardRoot.micText || keyboardRoot.micSource)
                    : keyboardRoot.micState === "processing" ? "Finishing…"
                    : keyboardRoot.micText
            }
            KeyButton {
                key: "mic_cancel"
                flex: 1.6
                text: "Cancel"
                onClicked: keyboardRoot.micAction("cancel")
            }
        }

        // Row 0: terminal/navigation header. Every key appears once on a layout (Kabu, Dec 22: repeated Alt, Super, Ctrl,
        // Tab, Shift, Backspace, - and / took critical space): the modifiers live only here.
        Row {
            visible: !keyboardRoot.micOpen
            width: parent.width
            height: layoutCol.rowHeight
            spacing: keyboardRoot.gap

            KeyButton { text: "Esc"; key: "Escape"; flex: 1.18; isModifier: true; onClicked: keyboardRoot.special("Escape", "Escape") }
            KeyButton { text: "Tab"; key: "Tab"; flex: 1.16; isModifier: true; onClicked: keyboardRoot.special("Tab", "\t") }
            KeyButton { visible: !keyboardRoot.loginOnly; text: "Ctrl"; key: "Control_L"; flex: 1.4; isModifier: true; active: keyboardRoot.ctrlActive; onClicked: keyboardRoot.ctrlActive = !keyboardRoot.ctrlActive }
            KeyButton { visible: !keyboardRoot.loginOnly; text: "Alt"; key: "Alt_L"; flex: 1.14; isModifier: true; active: keyboardRoot.altActive; onClicked: keyboardRoot.altActive = !keyboardRoot.altActive }
            KeyButton { visible: !keyboardRoot.loginOnly; text: "Super"; key: "Super_L"; flex: 1.65; isModifier: true; active: keyboardRoot.superActive; onClicked: keyboardRoot.superActive = !keyboardRoot.superActive }
            KeyButton { text: "←"; key: "Left"; flex: 0.9; isModifier: true; onClicked: keyboardRoot.special("Left", "") }
            KeyButton { text: "↑"; key: "Up"; flex: 0.9; isModifier: true; onClicked: keyboardRoot.special("Up", "") }
            KeyButton { text: "↓"; key: "Down"; flex: 0.9; isModifier: true; onClicked: keyboardRoot.special("Down", "") }
            KeyButton { text: "→"; key: "Right"; flex: 0.9; isModifier: true; onClicked: keyboardRoot.special("Right", "") }
            KeyButton {
                visible: !keyboardRoot.loginOnly && keyboardRoot.micAvailable
                key: "mic_record"
                text: keyboardRoot.micSource ? "Mic" : "No mic"
                flex: 1.1
                onClicked: if (keyboardRoot.micSource) keyboardRoot.micAction("record")
            }
            KeyButton {
                visible: !keyboardRoot.loginOnly && keyboardRoot.micAvailable && keyboardRoot.micCount > 0
                key: "mic_next"
                text: (keyboardRoot.micSource || "Select mic") + (keyboardRoot.micCount > 1 ? " ›" : "")
                flex: 1.8
                onClicked: keyboardRoot.micAction("next")
            }
        }

        // Row 1: Numbers / Symbols
        Row {
            width: parent.width
            height: layoutCol.rowHeight
            spacing: keyboardRoot.gap

            Repeater {
                model: [
                    {t: "`", s: "~", k: "grave"},
                    {t: "1", s: "!", k: "1"},
                    {t: "2", s: "@", k: "2"},
                    {t: "3", s: "#", k: "3"},
                    {t: "4", s: "$", k: "4"},
                    {t: "5", s: "%", k: "5"},
                    {t: "6", s: "^", k: "6"},
                    {t: "7", s: "&", k: "7"},
                    {t: "8", s: "*", k: "8"},
                    {t: "9", s: "(", k: "9"},
                    {t: "0", s: ")", k: "0"},
                    {t: "-", s: "_", k: "minus"},
                    {t: "=", s: "+", k: "equal"}
                ]
                delegate: KeyButton {
                    required property var modelData
                    visible: !keyboardRoot.compact || /^[0-9]$/.test(modelData.t)
                    text: keyboardRoot.shiftLabels ? modelData.s : modelData.t
                    key: modelData.k
                    flex: 1.0
                    onClicked: keyboardRoot.character(text, modelData.k)
                }
            }

            KeyButton {
                visible: !keyboardRoot.compact
                text: "⌫"; key: "BackSpace"; flex: 1.5; isModifier: true
                accentColor: keyboardRoot.theme.warning
                onClicked: keyboardRoot.backspace()
            }
        }

        // Row 2: QWERTY Row 1
        Row {
            width: parent.width
            height: layoutCol.rowHeight
            spacing: keyboardRoot.gap

            Repeater {
                model: keyboardRoot.symbolsActive
                    ? ["!", "@", "#", "$", "%", "^", "&", "*", "(", ")"]
                    : ["q", "w", "e", "r", "t", "y", "u", "i", "o", "p"]
                delegate: KeyButton {
                    required property string modelData
                    text: keyboardRoot.symbolsActive ? modelData : (keyboardRoot.isUpper ? modelData.toUpperCase() : modelData)
                    key: modelData
                    flex: 1.0
                    onClicked: keyboardRoot.character(text, modelData)
                }
            }

            KeyButton {
                visible: !keyboardRoot.compact
                text: keyboardRoot.shiftLabels ? "{" : "["
                key: "bracketleft"
                flex: 1.0
                onClicked: keyboardRoot.character(text, "bracketleft")
            }
            KeyButton {
                visible: !keyboardRoot.compact
                text: keyboardRoot.shiftLabels ? "}" : "]"
                key: "bracketright"
                flex: 1.0
                onClicked: keyboardRoot.character(text, "bracketright")
            }
            KeyButton {
                visible: !keyboardRoot.compact
                text: keyboardRoot.shiftLabels ? "|" : "\\"
                key: keyboardRoot.shiftLabels ? "bar" : "backslash"
                flex: 1.0
                onClicked: keyboardRoot.character(text, keyboardRoot.shiftLabels ? "bar" : "backslash")
            }
        }

        // Row 3: Home Row
        Row {
            width: parent.width
            height: layoutCol.rowHeight
            spacing: keyboardRoot.gap

            KeyButton {
                visible: !keyboardRoot.compact
                text: "Caps"; key: "Caps_Lock"; flex: 1.3; isModifier: true
                active: keyboardRoot.capsActive
                accentColor: keyboardRoot.theme.cursor
                onClicked: keyboardRoot.capsActive = !keyboardRoot.capsActive
            }

            Repeater {
                // Symbol layer: only what this layout shows nowhere else unshifted. Wide keeps ; ' [ ] \\ , . / - = `
                // on their own keys; compact keeps / | - , . on its bottom row.
                model: keyboardRoot.symbolsActive
                    ? (keyboardRoot.compact ? ["`", "~", "_", "=", "+", "[", "]", "{", "}"] : ["~", "_", "+", "{", "}", "|"])
                    : ["a", "s", "d", "f", "g", "h", "j", "k", "l"]
                delegate: KeyButton {
                    required property string modelData
                    text: keyboardRoot.symbolsActive ? modelData : (keyboardRoot.isUpper ? modelData.toUpperCase() : modelData)
                    key: modelData
                    flex: 1.0
                    onClicked: keyboardRoot.character(text, modelData)
                }
            }

            KeyButton {
                visible: !keyboardRoot.compact
                text: keyboardRoot.shiftLabels ? ":" : ";"
                key: "semicolon"
                flex: 0.9
                onClicked: keyboardRoot.character(text, "semicolon")
            }
            KeyButton {
                visible: !keyboardRoot.compact
                text: keyboardRoot.shiftLabels ? "\"" : "'"
                key: "apostrophe"
                flex: 0.9
                onClicked: keyboardRoot.character(text, "apostrophe")
            }

            KeyButton {
                visible: !keyboardRoot.compact
                text: "⏎"; key: "Return"; flex: 1.6; isModifier: true
                accentColor: keyboardRoot.theme.accent
                onClicked: keyboardRoot.enterRequested()
            }
        }

        // Row 4: Bottom Row
        Row {
            width: parent.width
            height: layoutCol.rowHeight
            spacing: keyboardRoot.gap

            KeyButton {
                text: "⇧"; key: "Shift_L"; flex: 1.6; isModifier: true
                active: keyboardRoot.shiftActive || keyboardRoot.capsActive
                accentColor: keyboardRoot.theme.accent
                onClicked: {
                    if (keyboardRoot.capsActive) keyboardRoot.capsActive = false
                    else keyboardRoot.shiftActive = !keyboardRoot.shiftActive
                }
            }

            Repeater {
                model: keyboardRoot.symbolsActive
                    ? (keyboardRoot.compact ? ["\\", ";", ":", "'", "\"", "<", ">", "?"] : [":", "\"", "<", ">", "?"])
                    : ["z", "x", "c", "v", "b", "n", "m"]
                delegate: KeyButton {
                    required property string modelData
                    text: keyboardRoot.symbolsActive ? modelData : (keyboardRoot.isUpper ? modelData.toUpperCase() : modelData)
                    key: modelData
                    flex: 1.0
                    onClicked: keyboardRoot.character(text, modelData)
                }
            }

            KeyButton {
                visible: !keyboardRoot.compact
                text: keyboardRoot.shiftLabels ? "<" : ","
                key: "comma"
                flex: 1.0
                onClicked: keyboardRoot.character(text, "comma")
            }
            KeyButton {
                visible: !keyboardRoot.compact
                text: keyboardRoot.shiftLabels ? ">" : "."
                key: "period"
                flex: 1.0
                onClicked: keyboardRoot.character(text, "period")
            }
            KeyButton {
                visible: !keyboardRoot.compact
                text: keyboardRoot.shiftLabels ? "?" : "/"
                key: "slash"
                flex: 1.0
                onClicked: keyboardRoot.character(text, "slash")
            }

            KeyButton {
                visible: keyboardRoot.compact
                text: "⌫"; key: "BackSpace"; flex: 1.6; isModifier: true
                onClicked: keyboardRoot.backspace()
            }
        }

        // Row 5: Space / Controls Row
        Row {
            width: parent.width
            height: layoutCol.rowHeight
            spacing: keyboardRoot.gap

            KeyButton {
                text: keyboardRoot.symbolsActive ? "ABC" : "?123"
                key: "symbols_toggle"
                flex: 1.5
                isModifier: true
                active: keyboardRoot.symbolsActive
                accentColor: keyboardRoot.theme.cursor
                onClicked: keyboardRoot.symbolsActive = !keyboardRoot.symbolsActive
            }

            KeyButton { visible: keyboardRoot.compact; text: "/"; key: "slash"; onClicked: keyboardRoot.character("/", "slash") }
            KeyButton { visible: keyboardRoot.compact; text: "|"; key: "bar"; onClicked: keyboardRoot.character("|", "bar") }
            KeyButton { visible: keyboardRoot.compact; text: "-"; key: "minus"; onClicked: keyboardRoot.character("-", "minus") }
            KeyButton {
                text: "Space"
                key: "space"
                flex: keyboardRoot.compact ? 2.9 : 4.5
                onClicked: keyboardRoot.character(" ", "space")
            }

            KeyButton { visible: keyboardRoot.compact; text: ","; key: "comma"; onClicked: keyboardRoot.character(",", "comma") }
            KeyButton { visible: keyboardRoot.compact; text: "."; key: "period"; onClicked: keyboardRoot.character(".", "period") }
            KeyButton { visible: keyboardRoot.compact; text: "⏎"; key: "Return"; flex: 1.6; isModifier: true; onClicked: keyboardRoot.enterRequested() }
        }
    }

    // Key button delegate component
    component KeyButton: GlassSurface {
        id: btn
        contourLight: !keyboardRoot.loginOnly
        property string text: ""
        property string key: ""
        property real flex: 1.0
        property bool isModifier: false
        property bool active: false
        property color accentColor: keyboardRoot.theme.accent
        property int heldCount: 0
        readonly property bool keyFocused: (keyboardRoot.activeFocus || keyboardRoot.navActive) && keyboardRoot.focusedButton === btn
        signal clicked()

        readonly property real baseWidth: {
            const keys = Array.from(parent.children).filter(k => typeof k.flex === "number" && k.visible)
            const units = keys.reduce((total, k) => total + k.flex, 0)
            const span = Math.max(0, parent.width - (keys.length - 1) * keyboardRoot.gap)
            const start = keys.slice(0, keys.indexOf(btn)).reduce((n, k) => n + k.flex, 0)
            const unit = span / Math.max(1, units)
            return Math.round((start + flex) * unit) - Math.round(start * unit)
        }

        width: baseWidth
        height: parent.height
        radius: Glass.cornerFor(Math.min(btn.width, btn.height) / 2)

        color: keyFocused ? keyboardRoot.theme.withAlpha(keyboardRoot.theme.cursor, keyboardRoot.theme.selectionOpacity)
            : heldCount > 0 ? keyboardRoot.theme.withAlpha(keyboardRoot.theme.accent, keyboardRoot.theme.selectionOpacity) : active
            ? keyboardRoot.theme.withAlpha(accentColor, keyboardRoot.theme.selectionOpacity)
            : hover.hovered
                ? keyboardRoot.theme.withAlpha(accentColor, keyboardRoot.theme.hoverOpacity)
                : keyboardRoot.theme.withAlpha(keyboardRoot.theme.fg, isModifier ? keyboardRoot.theme.outlineOpacity : keyboardRoot.theme.outlineOpacity / 2)

        hairline: active || hover.hovered || heldCount > 0 || keyFocused
        borderColor: keyFocused ? keyboardRoot.theme.cursor : (active ? accentColor : keyboardRoot.theme.outlineColor)

        Text {
            anchors.centerIn: parent
            text: btn.text
            clip: true
            elide: Text.ElideRight
            color: keyboardRoot.theme.fg
            font.family: keyboardRoot.theme.fontFamily
            width: Math.max(1, btn.width - 2)
            horizontalAlignment: Text.AlignHCenter
            fontSizeMode: Text.HorizontalFit
            minimumPixelSize: Math.min(11, font.pixelSize)
            readonly property real labelFactor: btn.text.length > 1 ? 0.33 : 0.46
            font.pixelSize: Math.round(Math.max(10, Math.min(21, btn.height * labelFactor, btn.width * 0.62)))
            font.weight: btn.isModifier || btn.active ? Font.DemiBold : Font.Medium
            textFormat: Text.PlainText
        }

        HoverHandler { id: hover }
    }

    // One native grab per keyboard. Group contacts by id so a thumb can hold
    // Shift or Ctrl while the other hand taps a succession of keys.
    property var contacts: ({})
    property int touchCount: 0
    property int maxConcurrent: 0

    function modifierName(key) {
        if (/^Shift_/.test(key)) return "shiftActive"
        if (/^Control_/.test(key)) return "ctrlActive"
        if (/^Alt_/.test(key)) return "altActive"
        if (/^Super_/.test(key)) return "superActive"
        return ""
    }

    function keyAt(point) {
        const pos = layoutCol.mapFromItem(touches, point.x, point.y)
        const row = layoutCol.childAt(pos.x, pos.y)
        if (!row) return null
        const local = row.mapFromItem(layoutCol, pos.x, pos.y)
        const button = row.childAt(local.x, local.y) as KeyButton
        return button && button.visible && button.key ? button : null
    }

    function beginContacts(points) {
        const strokes = []
        // Process modifiers first even if both fingers arrive in the same frame.
        for (const point of points) {
            if (contacts[point.pointId]) continue
            const button = keyAt(point)
            if (!button) continue
            const mod = modifierName(button.key)
            const contact = { button: button, key: button.key, mod: mod, used: false, start: Date.now() }
            contacts[point.pointId] = contact
            button.heldCount++
            if (mod) {
                contact.wasActive = keyboardRoot[mod]
                keyboardRoot[mod] = true
            } else strokes.push(contact)
        }
        touchCount = Object.keys(contacts).length
        maxConcurrent = Math.max(maxConcurrent, touchCount)
        for (const stroke of strokes) {
            // Layout changes and Return are activated only on a deliberate release.
            if (stroke.key.startsWith("mic_") || ["Return", "symbols_toggle", "Caps_Lock"].includes(stroke.button.key)) continue
            stroke.used = true
            markModifiers()
            stroke.button.clicked()
            restoreHeld()
        }
    }

    function markModifiers() {
        for (const contact of Object.values(contacts))
            if (contact.mod) contact.used = true
    }

    function restoreHeld() {
        for (const contact of Object.values(contacts))
            if (contact.mod) keyboardRoot[contact.mod] = true
    }

    function endContacts(points, cancel) {
        for (const point of points) {
            const c = contacts[point.pointId]
            if (!c) continue
            delete contacts[point.pointId]
            if (c.button) c.button.heldCount = Math.max(0, c.button.heldCount - 1)
            const same = !cancel && c.button && keyAt(point) === c.button
                && (!c.key.startsWith("mic_") || c.key === c.button.key)
            if (c.mod) {
                if (c.used) keyboardRoot[c.mod] = false
                else if (!same) keyboardRoot[c.mod] = c.wasActive
                else if (c.mod === "shiftActive" && compact && Date.now() - c.start >= Application.styleHints.mousePressAndHoldInterval) {
                    shiftActive = false
                    capsActive = !capsActive
                } else {
                    keyboardRoot[c.mod] = c.wasActive
                    c.button.clicked()
                }
            } else if (!c.used && same) {
                markModifiers()
                c.button.clicked()
            }
            restoreHeld()
        }
        touchCount = Object.keys(contacts).length
    }

    function releaseContacts() {
        for (const c of Object.values(contacts)) {
            if (c.button) c.button.heldCount = 0
            if (c.mod) keyboardRoot[c.mod] = false
        }
        contacts = ({})
        touchCount = 0
    }
    onVisibleChanged: {
        if (!visible && touchCount) releaseContacts()
        if (visible) home()
    }
    onEnabledChanged: if (!enabled && touchCount) releaseContacts()
    MultiPointTouchArea {
        id: touches
        anchors.fill: parent
        minimumTouchPoints: 1
        maximumTouchPoints: 10
        mouseEnabled: true
        onPressed: points => keyboardRoot.beginContacts(points)
        onReleased: points => keyboardRoot.endContacts(points, false)
        onCanceled: points => keyboardRoot.endContacts(points, true)
    }

}
