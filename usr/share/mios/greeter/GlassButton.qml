// AI-hint: Keyboard-operable glass pill button for the MiOS greeter (Enter/Space activate, focus ring).
// AI-related: usr/share/mios/greeter/shell.qml, usr/share/mios/quickshell/Theme.qml
import QtQuick

GlassSurface {
    id: button
    required property var theme
    property string text: ""
    property string keyHint: ""
    property string icon: ""
    property bool iconActive: false
    property bool primary: false
    property bool danger: false
    signal activated()

    activeFocusOnTab: true
    readonly property real padPx: Glass.panelPad
    readonly property real gapPx: Glass.gap
    implicitWidth: row.implicitWidth + padPx * 2
    implicitHeight: Math.round(theme.fontSize * 3.0)
    readonly property string tint: danger ? theme.error : (primary ? theme.accent : theme.bg)
    color: theme.withAlpha(tint, activeFocus || mouse.containsMouse ? theme.notificationOpacity
                          : (primary || danger ? theme.selectionOpacity : theme.panelOpacity))
    hairline: true
    borderColor: activeFocus ? theme.cursor : theme.outlineColor
    Behavior on color { ColorAnimation { duration: 120 } }

    Keys.onReturnPressed: activated()
    Keys.onEnterPressed: activated()
    Keys.onSpacePressed: activated()

    Row {
        id: row
        scale: Math.min(1, (button.width - button.gapPx) / Math.max(1, implicitWidth))
        anchors.centerIn: parent
        spacing: button.gapPx
        Text {
            visible: button.icon.length > 0
            text: button.icon
            color: button.iconActive ? button.theme.cursor : button.theme.fg
            font.family: button.theme.fontFamily
            font.pixelSize: Math.max(1, Math.min(button.height - 2 * Glass.inset, button.theme.appIcon))
            anchors.verticalCenter: parent.verticalCenter
        }
        Text {
            id: labelText
            text: button.text
            anchors.verticalCenter: parent.verticalCenter
            color: button.theme.fg
            font.family: button.theme.fontFamily
            font.pixelSize: button.theme.fontSize + 2
            font.bold: true
        }
        Text {
            visible: button.keyHint.length > 0
            text: button.keyHint
            color: button.theme.subtle
            font.family: button.theme.fontFamily
            font.pixelSize: button.theme.fontSize
            anchors.baseline: labelText.baseline
        }
    }

    MouseArea {
        id: mouse
        anchors.fill: parent
        hoverEnabled: true
        onClicked: { button.forceActiveFocus(); button.activated() }
    }
}
