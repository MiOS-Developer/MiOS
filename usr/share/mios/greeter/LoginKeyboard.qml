// AI-hint: Local-only keyboard for the Cage greeter. Edit only the active login
// TextInput. Nothing leaves this process until the existing greetd form submits.
// AI-related: usr/share/mios/greeter/shell.qml, GlassField.qml, tests/test-greeter.py
import QtQuick
import Quickshell.Io

KeyboardLayout {
    id: keys
    loginOnly: true
    required property var field
    signal fieldNavigation(string key)
    required property string devicesPath
    required property bool nativeDeviceScan
    required property string inputdCommand
    signal cancelRequested()

    property bool manual: false
    property bool expanded: true
    // The desktop's controller highlight does not require a text field to
    // surrender its target. Cage has no desktop OSK bridge, so with no
    // physical keyboard the greeter's own grid takes keyboard focus while
    // continuing to edit only the selected local login field.
    property bool deviceScanReady: false
    property bool physicalKeyboardPresent: false
    readonly property bool controllerFocusMode: expanded && deviceScanReady && !physicalKeyboardPresent
    // Same highlight/activation property as the authenticated dock's
    // VirtualKeyboard. No desktop bridge is opened in the greeter.
    navActive: controllerFocusMode && activeFocus
    visible: expanded
    onCharacter: (value, xkbKey) => edit(value)
    onBackspace: edit("Backspace")
    onEnterRequested: edit("Enter")
    onSpecial: (key, fallbackChar) => {
        if (!enabled || !expanded) return
        const keepGrid = keys.activeFocus
        if (key === "Escape") cancelRequested()
        else if (key === "Left" || key === "Right") {
            if (!field || !field.visible || !field.enabled) return
            if (!keepGrid) field.input.forceActiveFocus()
            if (key === "Left") field.input.cursorPosition = Math.max(0, field.input.cursorPosition - 1)
            else field.input.cursorPosition = Math.min(field.input.length, field.input.cursorPosition + 1)
        } else {
            fieldNavigation(key)
            if (keepGrid && keys.visible && keys.enabled)
                Qt.callLater(() => keys.forceActiveFocus())
        }
    }

    function resetModifiers() {
        shiftActive = false
        capsActive = false
        symbolsActive = false
        ctrlActive = false
        altActive = false
        superActive = false
    }
    onFieldChanged: resetModifiers()
    onExpandedChanged: {
        resetModifiers()
        if (expanded) home()
    }

    function toggle() {
        manual = true
        expanded = !expanded
        resetModifiers()
        if (field && field.visible && field.enabled) field.input.forceActiveFocus()
    }

    // Dry-run fixtures use public /proc descriptors. Production uses
    // mios-inputd's seat-aware sysfs/udev inventory, which excludes composite
    // mouse macro interfaces and configured emulated keyboards.
    function hasKeyboard(list) {
        for (const device of list.split(/\n\s*\n/)) {
            if (/^I:.*\bBus=0006\b|^S:.*\/virtual\/input\/|^N:.*(?:mios-vctl|virtio|virtual|uinput|crosvm|wayvnc)/im.test(device)) continue
            if (/^I:.*\bBus=0003\b/im.test(device)
                    && /^N:.*(?:Razer Viper Mini Signature Edition)/im.test(device)) continue
            if (/^I:.*\bBus=0003\b/im.test(device)
                    && /^N:.*(?:NanoKVMPro|NanoKVM Pro)/im.test(device)) continue
            const match = /^B: KEY=([0-9a-f ]+)$/im.exec(device)
            if (!match) continue
            const low = parseInt(match[1].trim().split(/\s+/).pop().slice(-8), 16)
            if ((low & 0x53ff0000) === 0x53ff0000) return true
        }
        return false
    }

    property string scanResult: ""
    Process {
        id: keyboardCheck
        command: [keys.inputdCommand, "osk", "check"]
        stdout: StdioCollector { onStreamFinished: keys.scanResult = text }
        onExited: (code, status) => keys.applyNativeScan(code, status)
    }

    function applyNativeScan(code, status) {
        let state = null
        if (code === 0 && status === 0) {
            try {
                const result = JSON.parse(scanResult)
                if (typeof result.physical_keyboard === "boolean") state = result.physical_keyboard
            } catch (e) { /* An unreadable inventory fails open to the local OSK. */ }
        }
        physicalKeyboardPresent = state === true
        deviceScanReady = true
        if (!manual) expanded = state !== true
    }

    // The native query reads seat-aware sysfs/udev metadata only; it never
    // opens an input event node. Poll quickly so hot-unplug updates focus
    // without waiting on the slower descriptor fixture refresh.
    function scanDevices() {
        if (nativeDeviceScan) {
            if (!keyboardCheck.running) {
                scanResult = ""
                keyboardCheck.running = true
            }
        } else {
            devices.reload()
        }
    }

    // Only public device descriptors in dry-run mode. Never open an input event device.
    FileView {
        id: devices
        path: keys.devicesPath
        printErrors: false
        preload: true
        onLoaded: if (!keys.nativeDeviceScan) keys.applyFixtureScan(text())
        onLoadFailed: {
            if (!keys.nativeDeviceScan) keys.applyFixtureScan("")
        }
    }
    function applyFixtureScan(text) {
        physicalKeyboardPresent = hasKeyboard(text)
        deviceScanReady = true
        if (!manual) expanded = !physicalKeyboardPresent
    }
    Timer {
        interval: 300
        running: !keys.manual
        repeat: true
        onTriggered: keys.scanDevices()
    }
    Component.onCompleted: if (nativeDeviceScan) scanDevices()

    function edit(value) {
        if (!enabled || !expanded || !field || !field.visible || !field.enabled) return
        const keepGrid = keys.activeFocus
        const input = field.input
        if (!keepGrid) input.forceActiveFocus()
        if (value === "Enter") {
            resetModifiers()
            field.accepted()
            if (keepGrid && keys.visible && keys.enabled)
                Qt.callLater(() => keys.forceActiveFocus())
            return
        }
        let start = input.selectionStart
        const end = input.selectionEnd
        if (value === "Backspace" && start === end && start > 0) {
            --start
            // The preceding character may have been entered with a physical IME.
            if (start > 0 && /[\uDC00-\uDFFF]/.test(input.getText(start, start + 1))) --start
        }
        if (start < end) input.remove(start, end)
        if (value !== "Backspace") {
            input.insert(start, value)
            shiftActive = false
        }
    }
}
