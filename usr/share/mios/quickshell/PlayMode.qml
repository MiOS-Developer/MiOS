// AI-hint: Window that asks how to run a game with an emulated and an installed version. `mios-game-catalogue --game-id` opens it with the choices in the environment and reads the answer from a private file; empty means closed.
// AI-related: src/mios-rs/mios-runtime/src/port/mios_game_catalogue/choice.rs, usr/share/mios/quickshell/SecretPrompt.qml, usr/share/mios/quickshell/GlassSurface.qml, usr/share/mios/quickshell/Glass.qml
import QtQuick
import QtQuick.Layouts
import Quickshell
import Quickshell.Io

FloatingWindow {
    id: playMode
    title: "MiOS  ·  Play game"
    implicitWidth: 660
    implicitHeight: row.implicitHeight + 2 * content.anchors.margins
    minimumSize: Qt.size(implicitWidth, implicitHeight)
    maximumSize: minimumSize
    color: theme.bg
    onClosed: answer("")

    property QtObject theme: Glass.theme
    // {title, label, modes, cover}
    readonly property var game: JSON.parse(Quickshell.env("MIOS_PLAY_MODE") || "{}")
    readonly property var modes: game.modes || []
    property string chosen: modes.includes("retroarch") ? "retroarch" : modes[0] || ""
    property bool gamepad: true

    component Label: Text {
        color: Glass.theme.fg
        font.family: Glass.theme.fontFamily
        font.pixelSize: Glass.theme.fontSize
        // A title is words, never markup.
        textFormat: Text.PlainText
        wrapMode: Text.WordWrap
        Layout.fillWidth: true
    }

    FocusScope {
        id: content
        anchors.fill: parent
        anchors.margins: 2 * Glass.gap
        focus: true
        Keys.onPressed: event => {
            const step = {
                [Qt.Key_Escape]: "cancel", [Qt.Key_Return]: "launch", [Qt.Key_Enter]: "launch",
                [Qt.Key_Left]: "move", [Qt.Key_Right]: "move", [Qt.Key_Up]: "move", [Qt.Key_Down]: "move"
            }[event.key]
            event.accepted = step !== undefined
            if (step) playMode.act(step)
        }

        RowLayout {
            id: row
            anchors.fill: parent
            spacing: 2 * Glass.gap

            Image {
                visible: playMode.game.cover ? true : false
                source: visible ? "file://" + encodeURI(playMode.game.cover).replace(/[?#]/g, encodeURIComponent) : ""
                fillMode: Image.PreserveAspectFit
                Layout.preferredWidth: 190
                Layout.preferredHeight: 0
                Layout.fillHeight: true
            }

            ColumnLayout {
                spacing: Glass.gap
                Layout.fillWidth: true

                Label { text: playMode.game.title || ""; font.pixelSize: theme.titleFontSize; font.bold: true; maximumLineCount: 2; elide: Text.ElideRight }
                Label { text: "Choose how to play" }

                Repeater {
                    model: [
                        { mode: "retroarch", text: "Emulated  ·  MiOS RetroArch" },
                        { mode: "native", text: "Native  ·  " + (playMode.game.label || "") }
                    ]
                    GlassSurface {
                        required property var modelData
                        readonly property bool there: playMode.modes.includes(modelData.mode)
                        objectName: modelData.mode
                        opacity: there ? 1 : 0.4
                        color: playMode.chosen === modelData.mode ? theme.accent : theme.outlineColor
                        Layout.fillWidth: true
                        Layout.preferredHeight: Glass.bar + 2 * Glass.inset

                        Label { anchors.fill: parent; anchors.leftMargin: Glass.panelPad; anchors.rightMargin: Glass.panelPad; text: parent.modelData.text; verticalAlignment: Text.AlignVCenter; wrapMode: Text.NoWrap; elide: Text.ElideRight }
                        TapHandler { enabled: parent.there; onTapped: playMode.answer(parent.modelData.mode) }
                    }
                }

                Label {
                    color: theme.muted
                    text: playMode.gamepad ? "D-pad or arrows to choose    ·    A to play    ·    B or Esc to cancel"
                                           : "Use the arrow keys and Enter to play, or Esc to cancel"
                }
                GlassSurface {
                    color: closing.hovered ? theme.outlineColor : "transparent"
                    borderColor: theme.muted
                    hairline: true
                    Layout.alignment: Qt.AlignRight
                    Layout.preferredWidth: 90
                    Layout.preferredHeight: Glass.bar

                    Text { anchors.centerIn: parent; text: "Cancel"; color: theme.fg; font.family: theme.fontFamily; font.pixelSize: theme.fontSize }
                    HoverHandler { id: closing }
                    TapHandler { onTapped: playMode.answer("") }
                }
            }
        }
    }

    Process {
        command: ["/usr/libexec/mios/mios-game-catalogue", "--gamepad-steps"]
        running: true
        // Only for the window in front: the same gamepad may be used in another.
        stdout: SplitParser { onRead: step => { if (content.Window.active) playMode.act(step) } }
        onExited: playMode.gamepad = false
    }

    // Not standard output: there Quickshell writes its log.
    FileView {
        id: reply
        path: Quickshell.env("MIOS_PLAY_REPLY") || ""
        preload: false
        atomicWrites: false
        blockWrites: true
    }

    function act(step) {
        if (step === "cancel") answer("")
        else if (step === "launch") answer(chosen)
        else if (modes.length) chosen = modes[(modes.indexOf(chosen) + 1) % modes.length]
    }
    function answer(mode) {
        if (mode && reply.path !== "") reply.setText(mode)
        Qt.quit()
    }
}
