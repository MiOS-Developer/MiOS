// AI-hint: Self-contained interactive on-screen keyboard for MiOS Dock and mobile surfaces.
// Styled with Phosh OSK mobile/terminal navigation bar and complete QWERTY/symbols layout.
// Types into the focused search field, else sends each key to the active window through the compositor (hl.dsp.send_shortcut).
// AI-related: usr/share/mios/quickshell/DockExpanded.qml, usr/share/mios/quickshell/Sidebar.qml, usr/share/mios/quickshell/Glass.qml
import QtQuick
import Quickshell as QS
import Quickshell.Hyprland
import Quickshell.Io

Item {
    id: keyboardRoot
    property QtObject theme: Theme {}
    property var targetInput: null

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
    implicitHeight: DockConfig.oskHeight

    GlassSurface {
        id: bgSurface
        anchors.fill: parent
        radius: Glass.cornerFor(height)
        color: theme.withAlpha(theme.bg, theme.panelOpacity)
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

            KeyButton { text: "Esc"; key: "Escape"; flex: 1.18; isModifier: true; onClicked: dispatchKey("Escape", "Escape") }
            KeyButton { text: "Tab"; key: "Tab"; flex: 1.16; isModifier: true; onClicked: dispatchKey("Tab", "\t") }
            KeyButton { text: "Ctrl"; key: "Control_L"; flex: 1.4; isModifier: true; active: keyboardRoot.ctrlActive; onClicked: keyboardRoot.ctrlActive = !keyboardRoot.ctrlActive }
            KeyButton { text: "Alt"; key: "Alt_L"; flex: 1.14; isModifier: true; active: keyboardRoot.altActive; onClicked: keyboardRoot.altActive = !keyboardRoot.altActive }
            KeyButton { text: "Super"; key: "Super_L"; flex: 1.65; isModifier: true; active: keyboardRoot.superActive; onClicked: keyboardRoot.superActive = !keyboardRoot.superActive }
            KeyButton { text: "|"; key: "bar"; visible: !keyboardRoot.compact; flex: 0.8; onClicked: dispatchChar("|", "bar") }
            KeyButton { text: "/"; key: "slash"; visible: !keyboardRoot.compact; flex: 0.8; onClicked: dispatchChar("/", "slash") }
            KeyButton { text: "-"; key: "minus"; visible: !keyboardRoot.compact; flex: 0.8; onClicked: dispatchChar("-", "minus") }
            KeyButton { text: "←"; key: "Left"; flex: 0.9; isModifier: true; onClicked: dispatchKey("Left", "") }
            KeyButton { text: "↑"; key: "Up"; flex: 0.9; isModifier: true; onClicked: dispatchKey("Up", "") }
            KeyButton { text: "↓"; key: "Down"; flex: 0.9; isModifier: true; onClicked: dispatchKey("Down", "") }
            KeyButton { text: "→"; key: "Right"; flex: 0.9; isModifier: true; onClicked: dispatchKey("Right", "") }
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
                    onClicked: dispatchChar(text, modelData.k)
                }
            }

            KeyButton {
                visible: !keyboardRoot.compact
                text: "⌫"; key: "BackSpace"; flex: 1.5; isModifier: true
                accentColor: theme.warning
                onClicked: dispatchBackspace()
            }
        }

        // Row 2: QWERTY Row 1
        Row {
            width: parent.width
            height: layoutCol.rowHeight
            spacing: keyboardRoot.gap

            KeyButton { visible: !keyboardRoot.compact; text: "⇥"; key: "Tab"; flex: 1.2; isModifier: true; onClicked: dispatchKey("Tab", "\t") }

            Repeater {
                model: keyboardRoot.symbolsActive
                    ? ["~", "`", "@", "$", "_", "&", "-", "+", "(", ")"]
                    : ["q", "w", "e", "r", "t", "y", "u", "i", "o", "p"]
                delegate: KeyButton {
                    text: keyboardRoot.symbolsActive ? modelData : (keyboardRoot.isUpper ? modelData.toUpperCase() : modelData)
                    key: modelData
                    flex: 1.0
                    onClicked: dispatchChar(text, modelData)
                }
            }

            KeyButton {
                visible: !keyboardRoot.compact
                text: keyboardRoot.symbolsActive ? "<" : (keyboardRoot.shiftActive ? "{" : "[")
                key: "bracketleft"
                flex: 1.0
                onClicked: dispatchChar(text, "bracketleft")
            }
            KeyButton {
                visible: !keyboardRoot.compact
                text: keyboardRoot.symbolsActive ? ">" : (keyboardRoot.shiftActive ? "}" : "]")
                key: "bracketright"
                flex: 1.0
                onClicked: dispatchChar(text, "bracketright")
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
                    onClicked: dispatchChar(text, modelData)
                }
            }

            KeyButton {
                visible: !keyboardRoot.symbolsActive && !keyboardRoot.compact
                text: keyboardRoot.shiftActive ? ":" : ";"
                key: "semicolon"
                flex: 0.9
                onClicked: dispatchChar(text, "semicolon")
            }
            KeyButton {
                visible: !keyboardRoot.symbolsActive && !keyboardRoot.compact
                text: keyboardRoot.shiftActive ? "\"" : "'"
                key: "apostrophe"
                flex: 0.9
                onClicked: dispatchChar(text, "apostrophe")
            }

            KeyButton {
                visible: !keyboardRoot.compact
                text: "⏎"; key: "Return"; flex: 1.6; isModifier: true
                accentColor: theme.accent
                onClicked: dispatchEnter()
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
                    onClicked: dispatchChar(text, modelData)
                }
            }

            KeyButton {
                visible: !keyboardRoot.symbolsActive && !keyboardRoot.compact
                text: keyboardRoot.shiftActive ? "<" : ","
                key: "comma"
                flex: 1.0
                onClicked: dispatchChar(text, "comma")
            }
            KeyButton {
                visible: !keyboardRoot.symbolsActive && !keyboardRoot.compact
                text: keyboardRoot.shiftActive ? ">" : "."
                key: "period"
                flex: 1.0
                onClicked: dispatchChar(text, "period")
            }
            KeyButton {
                visible: !keyboardRoot.symbolsActive && !keyboardRoot.compact
                text: keyboardRoot.shiftActive ? "?" : "/"
                key: "slash"
                flex: 1.0
                onClicked: dispatchChar(text, "slash")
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
                onClicked: dispatchBackspace()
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

            KeyButton { visible: !keyboardRoot.compact; text: "Ctrl"; key: "Control_L"; flex: 1.0; isModifier: true; active: keyboardRoot.ctrlActive; onClicked: keyboardRoot.ctrlActive = !keyboardRoot.ctrlActive }
            KeyButton { visible: !keyboardRoot.compact; text: "Super"; key: "Super_L"; flex: 1.0; isModifier: true; active: keyboardRoot.superActive; onClicked: keyboardRoot.superActive = !keyboardRoot.superActive }
            KeyButton { visible: !keyboardRoot.compact; text: "Alt"; key: "Alt_L"; flex: 1.0; isModifier: true; active: keyboardRoot.altActive; onClicked: keyboardRoot.altActive = !keyboardRoot.altActive }

            KeyButton { visible: keyboardRoot.compact; text: "/"; key: "slash"; onClicked: dispatchChar("/", "slash") }
            KeyButton { visible: keyboardRoot.compact; text: "|"; key: "bar"; onClicked: dispatchChar("|", "bar") }
            KeyButton { visible: keyboardRoot.compact; text: "-"; key: "minus"; onClicked: dispatchChar("-", "minus") }
            KeyButton {
                text: "Space"
                key: "space"
                flex: keyboardRoot.compact ? 2.9 : 4.5
                onClicked: dispatchChar(" ", "space")
            }

            KeyButton { visible: !keyboardRoot.compact; text: "Alt"; key: "Alt_R"; flex: 1.0; isModifier: true; active: keyboardRoot.altActive; onClicked: keyboardRoot.altActive = !keyboardRoot.altActive }
            KeyButton { visible: !keyboardRoot.compact; text: "Super"; key: "Super_R"; flex: 1.0; isModifier: true; active: keyboardRoot.superActive; onClicked: keyboardRoot.superActive = !keyboardRoot.superActive }
            KeyButton { visible: !keyboardRoot.compact; text: "⌫"; key: "BackSpace"; flex: 1.2; isModifier: true; onClicked: dispatchBackspace() }
            KeyButton { visible: keyboardRoot.compact; text: ","; key: "comma"; onClicked: dispatchChar(",", "comma") }
            KeyButton { visible: keyboardRoot.compact; text: "."; key: "period"; onClicked: dispatchChar(".", "period") }
            KeyButton { visible: keyboardRoot.compact; text: "⏎"; key: "Return"; flex: 1.6; isModifier: true; onClicked: dispatchEnter() }
        }
    }

    // Key button delegate component
    component KeyButton: Rectangle {
        id: btn
        property string text: ""
        property string key: ""
        property real flex: 1.0
        property bool isModifier: false
        property bool active: false
        property color accentColor: theme.accent
        property int heldCount: 0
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

        color: heldCount > 0 ? theme.withAlpha(theme.accent, 0.72) : active
            ? theme.withAlpha(accentColor, theme.selectionOpacity)
            : hover.hovered
                ? theme.withAlpha(accentColor, theme.hoverOpacity)
                : theme.withAlpha(theme.fg, isModifier ? 0.16 : 0.09)

        border.width: active || hover.hovered || heldCount ? Glass.hairline : 0
        border.color: active ? accentColor : theme.outlineColor

        Text {
            anchors.centerIn: parent
            text: btn.text
            color: btn.active ? btn.accentColor : theme.fg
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

    // Input dispatching logic
    function dispatchChar(charStr, xkbKey) {
        if (targetInput && (targetInput.activeFocus || targetInput.focus)) {
            targetInput.text = (targetInput.text || "") + charStr
            if (typeof targetInput.cursorPosition === "number")
                targetInput.cursorPosition = targetInput.text.length
        } else {
            const chord = chordFor(charStr)
            const mods = buildMods().split(" ").filter(m => m && m !== "SHIFT")
            // Ctrl+C is the C key even with Caps on: in a shortcut only the Shift key itself adds SHIFT to a letter.
            const letter = /^[A-Za-z]$/.test(charStr)
            if (mods.length && letter ? shiftActive : chord.shift) mods.push("SHIFT")
            sendHyprShortcut(mods.join(" "), chord.key || xkbKey)
        }
        if (shiftActive && !capsActive) shiftActive = false
        clearTemporaryMods()
    }

    function dispatchKey(xkbKey, fallbackChar) {
        if (targetInput && (targetInput.activeFocus || targetInput.focus)) {
            if (fallbackChar) targetInput.text = (targetInput.text || "") + fallbackChar
        } else {
            sendHyprShortcut(buildMods(), xkbKey)
        }
        clearTemporaryMods()
    }

    function dispatchBackspace() {
        if (targetInput && (targetInput.activeFocus || targetInput.focus)) {
            if (targetInput.text && targetInput.text.length > 0) {
                targetInput.text = targetInput.text.slice(0, -1)
                if (typeof targetInput.cursorPosition === "number")
                    targetInput.cursorPosition = targetInput.text.length
            }
        } else {
            sendHyprShortcut(buildMods(), "BackSpace")
        }
    }

    function dispatchEnter() {
        if (targetInput && (targetInput.activeFocus || targetInput.focus)) {
            if (typeof targetInput.accepted === "function") targetInput.accepted()
        } else {
            sendHyprShortcut(buildMods(), "Return")
        }
        clearTemporaryMods()
    }

    function buildMods() {
        const m = []
        if (ctrlActive) m.push("CTRL")
        if (altActive) m.push("ALT")
        if (superActive) m.push("SUPER")
        if (shiftActive) m.push("SHIFT")
        return m.join(" ")
    }

    function clearTemporaryMods() {
        if (ctrlActive) ctrlActive = false
        if (altActive) altActive = false
        if (superActive) superActive = false
    }

    // The compositor finds a key by the symbol it gives without modifiers (US layout), so "!" is the 1 key with SHIFT.
    function chordFor(charStr) {
        const names = ["grave", "1", "2", "3", "4", "5", "6", "7", "8", "9", "0", "minus", "equal", "bracketleft",
                       "bracketright", "backslash", "semicolon", "apostrophe", "comma", "period", "slash", "space"]
        const c = String(charStr)
        const plain = "`1234567890-=[]\\;',./ ".indexOf(c), shifted = "~!@#$%^&*()_+{}|:\"<>?".indexOf(c)
        if (c.length === 1 && plain >= 0) return { key: names[plain], shift: false }
        if (c.length === 1 && shifted >= 0) return { key: names[shifted], shift: true }
        if (/^[A-Za-z]$/.test(c)) return { key: c.toLowerCase(), shift: c !== c.toLowerCase() }
        return { key: "", shift: false }
    }

    function shortcutExpr(mods, keyName) {
        // The expanded dock that holds this keyboard has the keyboard focus, so without a window the key comes back to
        // the dock. The compositor's active window is still the application the person was in.
        return "hl.dsp.send_shortcut({mods = " + JSON.stringify(mods) + ", key = " + JSON.stringify(keyName) + ", window = \"activewindow\"})"
    }

    function sendHyprShortcut(mods, keyName) {
        if (keyName) Hyprland.dispatch(shortcutExpr(mods, keyName))
    }

    // Automation / testing IPC endpoint
    IpcHandler {
        target: "virtualkeyboard"
        enabled: keyboardRoot.visible   // every output has a keyboard; the shown one answers
        function press(k: string): bool {
            if (!k) return false
            if (k === "BackSpace" || k === "backspace") dispatchBackspace()
            else if (k === "Return" || k === "enter") dispatchEnter()
            else dispatchChar(k, k)
            return true
        }
        function state(): string {
            return JSON.stringify({
                visible: keyboardRoot.visible,
                contacts: keyboardRoot.touchCount,
                maxConcurrent: keyboardRoot.maxConcurrent,
                width: keyboardRoot.width,
                height: keyboardRoot.height,
                shift: keyboardRoot.shiftActive,
                caps: keyboardRoot.capsActive,
                ctrl: keyboardRoot.ctrlActive,
                alt: keyboardRoot.altActive,
                super: keyboardRoot.superActive,
                symbols: keyboardRoot.symbolsActive,
                hasTarget: keyboardRoot.targetInput !== null
            })
        }
    }
}
