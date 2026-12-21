// AI-hint: Glass text field for the MiOS greeter (label + rounded translucent input, accent ring on focus).
// AI-related: usr/share/mios/greeter/shell.qml, usr/share/mios/quickshell/Theme.qml
import QtQuick

FocusScope {
    id: field
    required property var theme
    property string label: ""
    property string placeholder: ""
    property string hint: ""
    property bool secret: false
    property alias text: input.text
    property alias input: input
    signal accepted()

    readonly property real insetPx: Glass.inset
    readonly property real padPx: Glass.panelPad
    implicitHeight: caption.implicitHeight + box.height + insetPx
    implicitWidth: 360

    Text {
        id: caption
        text: field.label
        textFormat: Text.PlainText
        width: parent.width
        wrapMode: Text.Wrap
        color: field.theme.subtle
        font.family: field.theme.fontFamily
        font.pixelSize: field.theme.fontSize + 1
        font.bold: true
    }
    Text {
        anchors.right: parent.right
        anchors.baseline: caption.baseline
        text: field.hint
        visible: field.activeFocus && field.hint.length > 0
        color: field.theme.muted
        font.family: field.theme.fontFamily
        font.pixelSize: field.theme.fontSize
    }

    GlassSurface {
        id: box
        anchors.top: caption.bottom
        anchors.topMargin: field.insetPx
        width: parent.width
        height: Math.round(field.theme.fontSize * 3.4)
        color: field.theme.withAlpha(field.theme.bg, field.activeFocus ? field.theme.selectionOpacity : field.theme.panelOpacity)
        hairline: true
        borderColor: field.activeFocus ? field.theme.cursor : field.theme.outlineColor
        Behavior on borderColor { ColorAnimation { duration: 120 } }

        TextInput {
            id: input
            anchors.fill: parent
            anchors.leftMargin: field.padPx
            anchors.rightMargin: field.padPx
            verticalAlignment: TextInput.AlignVCenter
            focus: true
            clip: true
            color: field.theme.fg
            selectionColor: field.theme.accent
            selectedTextColor: field.theme.fg
            font.family: field.theme.fontFamily
            font.pixelSize: field.theme.fontSize + 4
            echoMode: field.secret ? TextInput.Password : TextInput.Normal
            passwordCharacter: "•"
            passwordMaskDelay: 0
            inputMethodHints: field.secret ? (Qt.ImhHiddenText | Qt.ImhSensitiveData | Qt.ImhNoPredictiveText) : Qt.ImhNoPredictiveText
            onAccepted: field.accepted()
        }
        Text {
            anchors.fill: input
            verticalAlignment: Text.AlignVCenter
            text: field.placeholder
            visible: input.text.length === 0
            color: field.theme.muted
            font: input.font
        }
    }
}
