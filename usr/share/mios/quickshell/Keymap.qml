// AI-hint: Super+Escape keybind map: a centered glass overlay listing every desktop binding with its
// SSOT label (Theme.keymap: `mios-gen keymap-overlay`, written into theme.json by mios-sync-theme, from
// [desktop.hyprland] bindings, launcher and terminal keys, [keybindings] actions, the [keybindings.global] rows with
// their bypass chords and the controller map). A row may also carry the registry's device values (mouse, touch,
// touchpad, console; flat or under `devices`). Those are folded into ONE dimmed line under the row's label, drawn
// only for a row that sets one to something other than "none", so a map without them renders as the two-cell
// keys/label list and a map with all of them adds no grid column. A row's `controller` is not repeated (the
// controller map is already listed as rows) and `remote` is not drawn (it holds references to other devices, not
// chords). The card is scaled down to the output when it would be larger. Escape or the keymap chord closes it. No
// chord is declared here: the open chord is the compositor's bind of the `keymap` row.
// AI-related: usr/share/mios/mios.toml [desktop.hyprland].bindings, tools/native/mios-gen/src/global_bindings.rs, usr/libexec/mios/mios-sync-theme
import QtQuick
import Quickshell as QS
import Quickshell.Io
import Quickshell.Wayland
import Quickshell.Hyprland

QS.PanelWindow {
    id: keymap
    property QtObject theme: Theme {}
    property bool open: false
    // Device values of a [[keybindings.global.bindings]] row the overlay draws, in display order. "none" is the SSOT's
    // one unbind word.
    readonly property var deviceOrder: ["mouse", "touch", "touchpad", "console"]
    readonly property var deviceTitles: ({ mouse: "Mouse", touch: "Touch", touchpad: "Touchpad", console: "Console" })
    // Keys of a binding table that describe the binding and are never a chord of their own.
    readonly property var bindingMeta: ["chord", "bypass", "passthrough", "contexts", "trigger"]
    // The card never exceeds the output: 1, or the factor that fits it.
    readonly property real fit: screen && card.implicitWidth > 0 && card.implicitHeight > 0
        ? Math.min(1, screen.width / card.implicitWidth, screen.height / card.implicitHeight) : 1

    // One device value as display text; "" when it is unset or "none". A string is a chord; a table is either a
    // binding ({chord, bypass, passthrough, contexts}; no chord means unset) or a per-target map ({tmux, native,
    // plain}); a list is alternative chords.
    function deviceText(v) {
        if (v === undefined || v === null) return ""
        if (typeof v === "string") return v.trim() === "" || v.trim().toLowerCase() === "none" ? "" : v.trim()
        if (typeof v === "number") return String(v)
        if (Array.isArray(v)) return v.map(x => deviceText(x)).filter(x => x !== "").join(" / ")
        if (typeof v !== "object") return ""
        if (bindingMeta.some(key => v[key] !== undefined)) {
            const c = deviceText(v.chord), b = deviceText(v.bypass)
            return c === "" ? "" : (b === "" ? c : c + " / " + b)
        }
        const out = []
        for (const key of Object.keys(v)) {
            const t = deviceText(v[key])
            if (t !== "") out.push(key + " " + t)
        }
        return out.join(", ")
    }
    function deviceValue(e, name) {
        if (!e) return ""
        const t = deviceText(e[name])
        return t !== "" || !e.devices ? t : deviceText(e.devices[name])
    }
    // A row's bound devices as one line: "Mouse <chord> · Console <chord>"; "" when it binds none.
    function deviceSummary(e) {
        const out = []
        for (const name of deviceOrder) {
            const t = deviceValue(e, name)
            if (t !== "") out.push(deviceTitles[name] + " " + t)
        }
        return out.join(" · ")
    }
    // Grid cells {t: text, d: device line, keys: bool}, row-major over `columns` column-major groups.
    function cells(k, columns) {
        const half = Math.ceil(k.length / columns)
        const out = []
        for (let r = 0; r < half; r++)
            for (let c = 0; c < columns; c++) {
                const e = k[c * half + r]
                out.push({ t: e ? String(e.keys || "") : "", d: "", keys: true },
                         { t: e ? String(e.label || "") : "", d: e ? deviceSummary(e) : "", keys: false })
            }
        return out
    }

    WlrLayershell.namespace: "mios-keymap"
    WlrLayershell.layer: WlrLayer.Overlay
    WlrLayershell.keyboardFocus: open ? WlrKeyboardFocus.OnDemand : WlrKeyboardFocus.None
    exclusionMode: QS.ExclusionMode.Ignore
    visible: open
    implicitWidth: card.implicitWidth * fit
    implicitHeight: card.implicitHeight * fit
    color: "transparent"

    HyprlandFocusGrab {
        windows: [keymap]
        active: keymap.open
        onCleared: keymap.open = false
    }

    IpcHandler {
        target: "keymap"
        function toggle(): void { keymap.open = !keymap.open }
        function close(): void { keymap.open = false }
    }

    GlassSurface {
        id: card
        // Two columns, plus one per 24 rows, so the generated map (keyboard + controller) fits the output height.
        readonly property int columns: Math.max(2, Math.ceil((keymap.theme.keymap || []).length / 24))
        implicitWidth: grid.implicitWidth + 2 * Glass.panelPad
        implicitHeight: title.implicitHeight + grid.implicitHeight + 2 * Glass.panelPad + Glass.gap
        // the island's glass (GlassSurface) at the notification legibility alpha; no outline (hyprglass draws the rim)
        color: keymap.theme.withAlpha(Glass.fillHex, keymap.theme.notificationOpacity)
        focus: keymap.open
        scale: keymap.fit
        transformOrigin: Item.TopLeft
        Keys.onEscapePressed: keymap.open = false

        Text {
            id: title
            anchors.top: parent.top
            anchors.topMargin: Glass.panelPad
            anchors.horizontalCenter: parent.horizontalCenter
            text: "Keybinds"
            color: keymap.theme.fg
            font.family: keymap.theme.fontFamily
            font.pixelSize: keymap.theme.titleFontSize
            font.bold: true
        }
        Grid {
            id: grid
            anchors.top: title.bottom
            anchors.topMargin: Glass.gap
            anchors.horizontalCenter: parent.horizontalCenter
            columns: card.columns * 2
            columnSpacing: 2 * Glass.gap
            rowSpacing: Glass.inset
            // Column-major halves so the list reads top-to-bottom in each column.
            readonly property var rows: keymap.cells(keymap.theme.keymap || [], card.columns)
            Repeater {
                model: grid.rows
                delegate: Column {
                    id: cell
                    required property var modelData
                    Text {
                        text: cell.modelData.t
                        color: cell.modelData.keys ? keymap.theme.cursor : keymap.theme.fg
                        font.family: keymap.theme.fontFamily
                        font.pixelSize: keymap.theme.fontSize
                        font.bold: cell.modelData.keys
                    }
                    // the row's other input devices; absent for a row that binds none
                    Text {
                        visible: text !== ""
                        text: cell.modelData.d
                        color: keymap.theme.fg
                        opacity: 0.7
                        font.family: keymap.theme.fontFamily
                        font.pixelSize: keymap.theme.fontSize
                    }
                }
            }
        }
    }
}
