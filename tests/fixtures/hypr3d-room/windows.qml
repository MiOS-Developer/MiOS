// AI-hint: Test windows of the 3D room's picture tests: "page" (glass page with 1-px rules, white dots and round text), "moving" (the page with a moving mark), "rear" (dense text), "front" (glass over it) and "white".
// AI-related: src/mios-rs/mios-tests/src/hyprland_and_3d/live/room.rs
import QtQuick
Window {
    id: w
    readonly property string kind: Qt.application.arguments[Qt.application.arguments.length - 1]
    readonly property bool page: kind === "page" || kind === "moving"
    width: kind === "front" ? 900 : 1400
    height: kind === "front" ? 560 : 900
    visible: true
    title: "mios-room-" + kind
    color: page ? "#99182230" : kind === "front" ? "#80101820" : "#ffffff"
    // room.rs measures at these places: rules at y 380..530, text at 80,620, dots at 760,620, nothing at 700..1300 x 140..280.
    Item {
        visible: w.page
        Repeater { model: 6; Rectangle { x: 40; y: 380 + 30 * index; width: 1320; height: 1; color: "#c8d0dc" } }
        Repeater { model: 96; Rectangle { x: 760 + 16 * (index % 16); y: 620 + 16 * Math.floor(index / 16); width: 3; height: 3; color: "#ffffff" } }
        Text { x: 80; y: 620; width: 440; height: 80; color: "#ffffff"; font.family: "monospace"; font.pixelSize: 30; text: "OCGQ 0689 oceadg\nSBDP 3580 bpqgse" }
    }
    Rectangle { visible: w.kind === "moving"; y: 780; width: 60; height: 60; color: "#ffffff"; NumberAnimation on x { from: 40; to: 1300; duration: 2000; loops: Animation.Infinite; running: w.kind === "moving" } }
    Text { visible: w.kind === "rear"; anchors.fill: parent; clip: true; color: "#000000"; font.family: "monospace"; font.pixelSize: 14; text: Array(60).fill("The quick brown fox jumps over the lazy dog 0123456789 ".repeat(4)).join("\n") }
    Text { visible: w.kind === "front"; x: 20; y: 20; color: "#ffffff"; font.family: "monospace"; font.pixelSize: 16; text: Array(12).fill("$ ls -l /usr/share/mios").join("\n") }
}
