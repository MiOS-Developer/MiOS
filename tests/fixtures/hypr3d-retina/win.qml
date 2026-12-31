// AI-hint: Test window of src/mios-rs/mios-tests/src/hyprland_and_3d/live/spawn.rs, laid out as card.html: two 40x40 markers around the centre, a grating of one-pixel lines, three lines of 12 and 16 px text, a marker in each corner.
// Arguments: <title> <w> <h> <first marker's colour> <second marker's colour> [fixed]; "fixed" refuses a smaller size.
import QtQuick
Window {
    id: w
    property var a: Qt.application.arguments
    // the arguments after the .qml file (the runtime may or may not keep the "--" separator)
    property var args: { var i = 0; while (i < a.length && !String(a[i]).endsWith(".qml")) i++; var r = a.slice(i + 1); return r.length && r[0] === "--" ? r.slice(1) : r }
    property int cx: Math.floor(width / 2)
    property int cy: Math.floor(height / 2)
    property bool fixed: args[5] === "fixed"
    width: Number(args[1]); height: Number(args[2])
    minimumWidth: fixed ? Number(args[1]) : 1; minimumHeight: fixed ? Number(args[2]) : 1
    visible: true; color: "#ffffff"; title: args[0]
    Rectangle { x: w.cx - 140; y: w.cy - 110; width: 40; height: 40; color: w.args[3] }
    Rectangle { x: w.cx + 100; y: w.cy + 70; width: 40; height: 40; color: w.args[4] }
    Row { x: w.cx - 90; y: w.cy - 110
        Repeater { model: 120; Rectangle { width: 1; height: 40; color: index % 2 ? "#ffffff" : "#000000" } } }
    component Line: Text { x: w.cx - 140; color: "#000000"; font.family: "GeistMono Nerd Font Mono"; font.pixelSize: 12 }
    Line { y: w.cy - 58; text: "MiOS Hypr3D 0123 xhg" }
    Line { y: w.cy - 28; text: "MiOS 16px xhg"; font.pixelSize: 16 }
    Line { y: w.cy; text: "The quick brown fox" }
    Rectangle { width: 20; height: 20; color: "#ffff00" }
    Rectangle { anchors.right: parent.right; width: 20; height: 20; color: "#00ffff" }
    Rectangle { anchors.bottom: parent.bottom; width: 20; height: 20; color: "#ff00ff" }
    Rectangle { anchors.right: parent.right; anchors.bottom: parent.bottom; width: 20; height: 20; color: "#00ff00" }
}
