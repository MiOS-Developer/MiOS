// AI-hint: A window that asks for every frame of the screen.
// AI-related: src/mios-rs/mios-tests/src/hyprland_and_3d/live/framerate.rs
import QtQuick

Window {
    width: 320
    height: 220
    visible: true
    title: "mios-fr-anim"
    color: "#202040"
    Rectangle {
        width: 80
        height: 80
        color: "#e04020"
        anchors.centerIn: parent
        NumberAnimation on rotation { from: 0; to: 360; duration: 900; loops: Animation.Infinite }
    }
}
