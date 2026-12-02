// AI-hint: Keyboard-operable glass pill button for the MiOS greeter (Enter/Space activate, focus ring).
// AI-related: usr/share/mios/greeter/shell.qml, usr/share/mios/quickshell/Theme.qml
import QtQuick

Rectangle {
    id: button
    required property var theme
    property string text: ""
    property string keyHint: ""
    property bool primary: false
    property bool danger: false
    signal activated()

    activeFocusOnTab: true
    readonly property real hairlinePx: (theme.design && theme.design.hairline_px) ? theme.design.hairline_px : 1
    readonly property real padPx: (theme.design && theme.design.panel_pad_px) ? theme.design.panel_pad_px : 14
    readonly property real gapPx: (theme.design && theme.design.gap_px) ? theme.design.gap_px : theme.edgeMargin
    implicitWidth: row.implicitWidth + padPx * 2
    implicitHeight: Math.round(theme.fontSize * 3.0)
    radius: Math.min(theme.radius, height / 2)
    readonly property string tint: danger ? theme.error : (primary ? theme.accent : theme.bg)
    color: theme.withAlpha(tint, activeFocus || mouse.containsMouse ? 0.92 : (primary ? 0.78 : 0.45))
    border.width: activeFocus ? hairlinePx * 2 : hairlinePx
    border.color: activeFocus ? theme.cursor : theme.outlineColor
    Rectangle {
        anchors.fill: parent
        anchors.margins: button.hairlinePx
        visible: button.radius > button.hairlinePx
        radius: Math.max(0, button.radius - button.hairlinePx)
        color: "transparent"
        border.width: button.hairlinePx
        border.color: button.theme.withAlpha(button.theme.fg, 0.16)
    }
    Behavior on color { ColorAnimation { duration: 120 } }

    Keys.onReturnPressed: activated()
    Keys.onEnterPressed: activated()
    Keys.onSpacePressed: activated()

    Row {
        id: row
        anchors.centerIn: parent
        spacing: button.gapPx
        Text {
            text: button.text
            color: button.theme.fg
            font.family: button.theme.fontFamily
            font.pixelSize: button.theme.fontSize + 2
            font.bold: true
        }
        Text {
            visible: button.keyHint.length > 0
            text: button.keyHint
            color: button.theme.withAlpha(button.theme.fg, 0.6)
            font.family: button.theme.fontFamily
            font.pixelSize: button.theme.fontSize
            anchors.baseline: parent.children[0].baseline
        }
    }

    MouseArea {
        id: mouse
        anchors.fill: parent
        hoverEnabled: true
        onClicked: { button.forceActiveFocus(); button.activated() }
    }
}
