// AI-hint: Self-contained interactive on-screen keyboard for MiOS Dock and mobile surfaces.
// Styled with Phosh OSK mobile/terminal navigation bar and complete QWERTY/symbols layout.
// Types into the focused search field; else, while a text field holds the input method (imBridge: OskBridge.qml), commits
// plain text through it; else sends each key to the active window through the compositor (hl.dsp.send_shortcut).
// AI-related: usr/share/mios/quickshell/DockExpanded.qml, usr/share/mios/quickshell/Sidebar.qml, usr/share/mios/quickshell/Glass.qml
import QtQuick
import Quickshell as QS
import Quickshell.Hyprland
import Quickshell.Io

KeyboardLayout {
    id: keyboardRoot
    property var targetInput: null
    // OskBridge.qml (the seat's input method) or null. Text without Ctrl/Alt/Super goes through it while it is active.
    property QtObject imBridge: null
    implicitHeight: DockConfig.oskHeight
    micAvailable: visible && navActive && !!imBridge && !targetInput && imBridge.voiceAllowed
    micState: micAvailable ? imBridge.voiceState : ""
    micText: micAvailable ? imBridge.voiceText : ""
    micSource: micAvailable && imBridge.selectedMic ? imBridge.selectedMic.label : ""
    micCount: micAvailable ? imBridge.microphones.length : 0
    onMicAction: action => { if (micAvailable) imBridge.voiceAction(action) }
    onMicAvailableChanged: {
        if (!micAvailable && touchCount) releaseContacts()
        if (!micAvailable && imBridge && imBridge.voiceState) imBridge.cancelVoice()
    }
    onCharacter: (value, xkbKey) => dispatchChar(value, xkbKey)
    onSpecial: (xkbKey, fallbackChar) => dispatchKey(xkbKey, fallbackChar)
    onBackspace: dispatchBackspace()
    onEnterRequested: dispatchEnter()

    // Input dispatching logic
    function dispatchChar(charStr, xkbKey) {
        if (micOpen) { imBridge.cancelVoice(); return }
        if (targetInput && (targetInput.activeFocus || targetInput.focus)) {
            targetInput.text = (targetInput.text || "") + charStr
            if (typeof targetInput.cursorPosition === "number")
                targetInput.cursorPosition = targetInput.text.length
        } else if (imBridge && imBridge.active && !ctrlActive && !altActive && !superActive) {
            imBridge.commit(charStr)   // the key's label already carries Shift/Caps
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
        if (micOpen) { imBridge.cancelVoice(); return }
        if (targetInput && (targetInput.activeFocus || targetInput.focus)) {
            if (fallbackChar) targetInput.text = (targetInput.text || "") + fallbackChar
        } else {
            sendHyprShortcut(buildMods(), xkbKey)
        }
        clearTemporaryMods()
    }

    function dispatchBackspace() {
        if (micOpen) { imBridge.cancelVoice(); return }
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
        if (micOpen) { imBridge.cancelVoice(); return }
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

    function shortcutExpr(mods, keyName, address) {
        // Only the compositor window that is currently verified, never an unscoped activewindow dispatch.
        if (!/^0x[0-9a-f]+$/.test(address || "")) return ""
        return "hl.dsp.send_shortcut({mods = " + JSON.stringify(mods) + ", key = " + JSON.stringify(keyName)
                + ", window = " + JSON.stringify("address:" + address) + "})"
    }

    function sendHyprShortcut(mods, keyName) {
        if (!keyName || !imBridge || !imBridge.local || !imBridge.keyboardVisible) return
        if (!imBridge.active && !imBridge.navigationRequested) return
        const address = imBridge.targetAddress
        if (!address || DockLamp.addressOf(Hyprland.activeToplevel) !== address) return
        const expr = shortcutExpr(mods, keyName, address)
        if (expr) Hyprland.dispatch(expr)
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
                hasTarget: keyboardRoot.targetInput !== null,
                micButtonVisible: keyboardRoot.micAvailable && !keyboardRoot.micOpen
                    && keyboardRoot.rowButtons(0).some(button => button.key === "mic_record" && button.width > 0),
                micReady: keyboardRoot.micAvailable && !keyboardRoot.micOpen && !!keyboardRoot.micSource,
                micState: keyboardRoot.micState
            })
        }
    }
}
