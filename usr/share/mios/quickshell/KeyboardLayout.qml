// AI-hint: Dock and Cage login share this local-only MiOS keyboard and contact tracking.
// Callers own all input routing. This component has no IPC or compositor dependency.
// AI-related: VirtualKeyboard.qml, ../greeter/LoginKeyboard.qml, tests/test-greeter.py
import QtQuick

Item {
    id: keyboardRoot
    property QtObject theme: Theme {}
    property bool loginOnly: false
    activeFocusOnTab: loginOnly
    property int cursorRow: 2
    property int cursorCol: 1
    // A controller drives the highlight without keyboard focus (the text field keeps it): navigate()/activateFocused().
    property bool navActive: false
    signal character(string value, string xkbKey)
    signal special(string xkbKey, string fallbackChar)
    signal backspace()
    signal enterRequested()
    signal exitFocus(int direction)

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
    function enterFocus(fromBottom) {
        const rows = visibleRows()
        if (rows.length === 0) return
        cursorRow = fromBottom ? rows.length - 1 : Math.min(2, rows.length - 1)
        const btns = rows[cursorRow]
        cursorCol = Math.max(0, Math.min(cursorCol, btns.length - 1))
        keyboardRoot.forceActiveFocus()
    }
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
        case Qt.Key_Left: moveHorizontal(-1); event.accepted = true; break
        case Qt.Key_Right: moveHorizontal(1); event.accepted = true; break
        case Qt.Key_Up: moveVertical(-1); event.accepted = true; break
        case Qt.Key_Down: moveVertical(1); event.accepted = true; break
        case Qt.Key_Return:
        case Qt.Key_Enter:
            if (focusedButton) focusedButton.clicked()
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
    // Keep ten letters across a phone. The wide layout also includes Tab,
    // brackets, punctuation and both sets of modifiers.
    readonly property bool compact: width < 15 * theme.appIcon + 14 * Glass.inset
    readonly property real gap: compact || height < 5 * theme.appIcon ? Math.max(1, Glass.inset / 2) : Glass.inset

    implicitWidth: parent ? parent.width : 800 // design-exempt: width fallback

    GlassSurface {
        id: bgSurface
        anchors.fill: parent
        radius: Glass.cornerFor(height)
        color: theme.withAlpha(theme.bg, theme.panelOpacity)
        specular: keyboardRoot.loginOnly
    }

    Column {
        id: layoutCol
        anchors.fill: parent
        anchors.margins: Glass.inset
        spacing: keyboardRoot.gap

        readonly property real availHeight: keyboardRoot.height - 2 * Glass.inset
        readonly property real rowHeight: Math.max(1, (availHeight - 5 * spacing) / 6)

        // Row 0: Phosh-styled terminal/navigation header bar
        Row {
            width: parent.width
            height: layoutCol.rowHeight
            spacing: keyboardRoot.gap

            KeyButton { text: "Esc"; key: "Escape"; flex: 1.18; isModifier: true; onClicked: keyboardRoot.special("Escape", "Escape") }
            KeyButton { text: "Tab"; key: "Tab"; flex: 1.16; isModifier: true; onClicked: keyboardRoot.special("Tab", "\t") }
            KeyButton { visible: !keyboardRoot.loginOnly; text: "Ctrl"; key: "Control_L"; flex: 1.4; isModifier: true; active: keyboardRoot.ctrlActive; onClicked: keyboardRoot.ctrlActive = !keyboardRoot.ctrlActive }
            KeyButton { visible: !keyboardRoot.loginOnly; text: "Alt"; key: "Alt_L"; flex: 1.14; isModifier: true; active: keyboardRoot.altActive; onClicked: keyboardRoot.altActive = !keyboardRoot.altActive }
            KeyButton { visible: !keyboardRoot.loginOnly; text: "Super"; key: "Super_L"; flex: 1.65; isModifier: true; active: keyboardRoot.superActive; onClicked: keyboardRoot.superActive = !keyboardRoot.superActive }
            KeyButton { text: "|"; key: "bar"; visible: !keyboardRoot.compact; flex: 0.8; onClicked: keyboardRoot.character("|", "bar") }
            KeyButton { text: "/"; key: "slash"; visible: !keyboardRoot.compact; flex: 0.8; onClicked: keyboardRoot.character("/", "slash") }
            KeyButton { text: "-"; key: "minus"; visible: !keyboardRoot.compact; flex: 0.8; onClicked: keyboardRoot.character("-", "minus") }
            KeyButton { text: "←"; key: "Left"; flex: 0.9; isModifier: true; onClicked: keyboardRoot.special("Left", "") }
            KeyButton { text: "↑"; key: "Up"; flex: 0.9; isModifier: true; onClicked: keyboardRoot.special("Up", "") }
            KeyButton { text: "↓"; key: "Down"; flex: 0.9; isModifier: true; onClicked: keyboardRoot.special("Down", "") }
            KeyButton { text: "→"; key: "Right"; flex: 0.9; isModifier: true; onClicked: keyboardRoot.special("Right", "") }
        }

        // Row 1: Numbers / Symbols
        Row {
            width: parent.width
            height: layoutCol.rowHeight
            spacing: keyboardRoot.gap

            Repeater {
                model: keyboardRoot.symbolsActive ? [
                    {t: "[", s: "{", k: "bracketleft"},
                    {t: "]", s: "}", k: "bracketright"},
                    {t: "{", s: "[", k: "braceleft"},
                    {t: "}", s: "]", k: "braceright"},
                    {t: "#", s: "#", k: "numbersign"},
                    {t: "%", s: "%", k: "percent"},
                    {t: "^", s: "^", k: "asciicircum"},
                    {t: "*", s: "*", k: "asterisk"},
                    {t: "+", s: "+", k: "plus"},
                    {t: "=", s: "=", k: "equal"},
                    {t: "\\", s: "|", k: "backslash"}
                ] : [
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
                    visible: !keyboardRoot.compact || keyboardRoot.symbolsActive || /^[0-9]$/.test(modelData.t)
                    text: keyboardRoot.shiftActive ? modelData.s : modelData.t
                    key: modelData.k
                    flex: 1.0
                    onClicked: keyboardRoot.character(text, modelData.k)
                }
            }

            KeyButton {
                visible: !keyboardRoot.compact
                text: "⌫"; key: "BackSpace"; flex: 1.5; isModifier: true
                accentColor: theme.warning
                onClicked: keyboardRoot.backspace()
            }
        }

        // Row 2: QWERTY Row 1
        Row {
            width: parent.width
            height: layoutCol.rowHeight
            spacing: keyboardRoot.gap

            KeyButton { visible: !keyboardRoot.compact; text: "⇥"; key: "Tab"; flex: 1.2; isModifier: true; onClicked: keyboardRoot.special("Tab", "\t") }

            Repeater {
                model: keyboardRoot.symbolsActive
                    ? ["~", "`", "@", "$", "_", "&", "-", "+", "(", ")"]
                    : ["q", "w", "e", "r", "t", "y", "u", "i", "o", "p"]
                delegate: KeyButton {
                    text: keyboardRoot.symbolsActive ? modelData : (keyboardRoot.isUpper ? modelData.toUpperCase() : modelData)
                    key: modelData
                    flex: 1.0
                    onClicked: keyboardRoot.character(text, modelData)
                }
            }

            KeyButton {
                visible: !keyboardRoot.compact
                text: keyboardRoot.symbolsActive ? "<" : (keyboardRoot.shiftActive ? "{" : "[")
                key: "bracketleft"
                flex: 1.0
                onClicked: keyboardRoot.character(text, "bracketleft")
            }
            KeyButton {
                visible: !keyboardRoot.compact
                text: keyboardRoot.symbolsActive ? ">" : (keyboardRoot.shiftActive ? "}" : "]")
                key: "bracketright"
                flex: 1.0
                onClicked: keyboardRoot.character(text, "bracketright")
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
                accentColor: theme.cursor
                onClicked: keyboardRoot.capsActive = !keyboardRoot.capsActive
            }

            Repeater {
                model: keyboardRoot.symbolsActive
                    ? ["*", "/", "=", "%", "\"", "'", ":", ";", "!", "?"]
                    : ["a", "s", "d", "f", "g", "h", "j", "k", "l"]
                delegate: KeyButton {
                    text: keyboardRoot.symbolsActive ? modelData : (keyboardRoot.isUpper ? modelData.toUpperCase() : modelData)
                    key: modelData
                    flex: 1.0
                    onClicked: keyboardRoot.character(text, modelData)
                }
            }

            KeyButton {
                visible: !keyboardRoot.symbolsActive && !keyboardRoot.compact
                text: keyboardRoot.shiftActive ? ":" : ";"
                key: "semicolon"
                flex: 0.9
                onClicked: keyboardRoot.character(text, "semicolon")
            }
            KeyButton {
                visible: !keyboardRoot.symbolsActive && !keyboardRoot.compact
                text: keyboardRoot.shiftActive ? "\"" : "'"
                key: "apostrophe"
                flex: 0.9
                onClicked: keyboardRoot.character(text, "apostrophe")
            }

            KeyButton {
                visible: !keyboardRoot.compact
                text: "⏎"; key: "Return"; flex: 1.6; isModifier: true
                accentColor: theme.accent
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
                accentColor: theme.accent
                onClicked: {
                    if (keyboardRoot.capsActive) keyboardRoot.capsActive = false
                    else keyboardRoot.shiftActive = !keyboardRoot.shiftActive
                }
            }

            Repeater {
                model: keyboardRoot.symbolsActive
                    ? ["\\", "|", "[", "]", "{", "}", "<", ">", ",", "."]
                    : ["z", "x", "c", "v", "b", "n", "m"]
                delegate: KeyButton {
                    text: keyboardRoot.symbolsActive ? modelData : (keyboardRoot.isUpper ? modelData.toUpperCase() : modelData)
                    key: modelData
                    flex: 1.0
                    onClicked: keyboardRoot.character(text, modelData)
                }
            }

            KeyButton {
                visible: !keyboardRoot.symbolsActive && !keyboardRoot.compact
                text: keyboardRoot.shiftActive ? "<" : ","
                key: "comma"
                flex: 1.0
                onClicked: keyboardRoot.character(text, "comma")
            }
            KeyButton {
                visible: !keyboardRoot.symbolsActive && !keyboardRoot.compact
                text: keyboardRoot.shiftActive ? ">" : "."
                key: "period"
                flex: 1.0
                onClicked: keyboardRoot.character(text, "period")
            }
            KeyButton {
                visible: !keyboardRoot.symbolsActive && !keyboardRoot.compact
                text: keyboardRoot.shiftActive ? "?" : "/"
                key: "slash"
                flex: 1.0
                onClicked: keyboardRoot.character(text, "slash")
            }

            KeyButton {
                visible: !keyboardRoot.compact
                text: "⇧"; key: "Shift_R"; flex: 1.6; isModifier: true
                active: keyboardRoot.shiftActive
                accentColor: theme.accent
                onClicked: keyboardRoot.shiftActive = !keyboardRoot.shiftActive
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
                accentColor: theme.cursor
                onClicked: keyboardRoot.symbolsActive = !keyboardRoot.symbolsActive
            }

            KeyButton { visible: !keyboardRoot.loginOnly && !keyboardRoot.compact; text: "Ctrl"; key: "Control_L"; flex: 1.0; isModifier: true; active: keyboardRoot.ctrlActive; onClicked: keyboardRoot.ctrlActive = !keyboardRoot.ctrlActive }
            KeyButton { visible: !keyboardRoot.loginOnly && !keyboardRoot.compact; text: "Super"; key: "Super_L"; flex: 1.0; isModifier: true; active: keyboardRoot.superActive; onClicked: keyboardRoot.superActive = !keyboardRoot.superActive }
            KeyButton { visible: !keyboardRoot.loginOnly && !keyboardRoot.compact; text: "Alt"; key: "Alt_L"; flex: 1.0; isModifier: true; active: keyboardRoot.altActive; onClicked: keyboardRoot.altActive = !keyboardRoot.altActive }

            KeyButton { visible: keyboardRoot.compact; text: "/"; key: "slash"; onClicked: keyboardRoot.character("/", "slash") }
            KeyButton { visible: keyboardRoot.compact; text: "|"; key: "bar"; onClicked: keyboardRoot.character("|", "bar") }
            KeyButton { visible: keyboardRoot.compact; text: "-"; key: "minus"; onClicked: keyboardRoot.character("-", "minus") }
            KeyButton {
                text: "Space"
                key: "space"
                flex: keyboardRoot.compact ? 2.9 : 4.5
                onClicked: keyboardRoot.character(" ", "space")
            }

            KeyButton { visible: !keyboardRoot.loginOnly && !keyboardRoot.compact; text: "Alt"; key: "Alt_R"; flex: 1.0; isModifier: true; active: keyboardRoot.altActive; onClicked: keyboardRoot.altActive = !keyboardRoot.altActive }
            KeyButton { visible: !keyboardRoot.loginOnly && !keyboardRoot.compact; text: "Super"; key: "Super_R"; flex: 1.0; isModifier: true; active: keyboardRoot.superActive; onClicked: keyboardRoot.superActive = !keyboardRoot.superActive }
            KeyButton { visible: !keyboardRoot.compact; text: "⌫"; key: "BackSpace"; flex: 1.2; isModifier: true; onClicked: keyboardRoot.backspace() }
            KeyButton { visible: keyboardRoot.compact; text: ","; key: "comma"; onClicked: keyboardRoot.character(",", "comma") }
            KeyButton { visible: keyboardRoot.compact; text: "."; key: "period"; onClicked: keyboardRoot.character(".", "period") }
            KeyButton { visible: keyboardRoot.compact; text: "⏎"; key: "Return"; flex: 1.6; isModifier: true; onClicked: keyboardRoot.enterRequested() }
        }
    }

    // Key button delegate component
    component KeyButton: GlassSurface {
        id: btn
        property string text: ""
        property string key: ""
        property real flex: 1.0
        property bool isModifier: false
        property bool active: false
        property color accentColor: theme.accent
        property int heldCount: 0
        readonly property bool keyFocused: (keyboardRoot.activeFocus || keyboardRoot.navActive) && keyboardRoot.focusedButton === btn
        signal clicked()

        readonly property real baseWidth: {
            const keys = Array.from(parent.children).filter(k => typeof k.flex === "number" && k.visible)
            const units = keys.reduce((total, k) => total + k.flex, 0)
            const span = Math.max(0, parent.width - (keys.length - 1) * parent.spacing)
            const start = keys.slice(0, keys.indexOf(btn)).reduce((n, k) => n + k.flex, 0)
            const unit = span / Math.max(1, units)
            return Math.round((start + flex) * unit) - Math.round(start * unit)
        }

        width: baseWidth
        height: parent.height
        radius: Glass.cornerFor(Math.min(btn.width, btn.height) / 2)

        color: keyFocused ? theme.withAlpha(theme.cursor, theme.selectionOpacity)
            : heldCount > 0 ? theme.withAlpha(theme.accent, theme.selectionOpacity) : active
            ? theme.withAlpha(accentColor, theme.selectionOpacity)
            : hover.hovered
                ? theme.withAlpha(accentColor, theme.hoverOpacity)
                : theme.withAlpha(theme.fg, isModifier ? theme.outlineOpacity : theme.outlineOpacity / 2)

        hairline: active || hover.hovered || heldCount > 0 || keyFocused
        borderColor: keyFocused ? theme.cursor : (active ? accentColor : theme.outlineColor)

        Text {
            anchors.centerIn: parent
            text: btn.text
            color: theme.fg
            font.family: theme.fontFamily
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
        const button = row.childAt(local.x, local.y)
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
            const contact = { button: button, mod: mod, used: false, start: Date.now() }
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
            if (["Return", "symbols_toggle", "Caps_Lock"].includes(stroke.button.key)) continue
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
            if (c.mod) {
                if (c.used) keyboardRoot[c.mod] = false
                else if (!same) keyboardRoot[c.mod] = c.wasActive
                else if (c.mod === "shiftActive" && compact && Date.now() - c.start >= Qt.styleHints.mousePressAndHoldInterval) {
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
    onVisibleChanged: if (!visible && touchCount) releaseContacts()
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
