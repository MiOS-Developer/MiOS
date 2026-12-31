// AI-hint: Captures every open window and switches each capture on and off every few milliseconds, as a dock preview does but harder.
// AI-related: src/mios-rs/mios-tests/src/hyprland_and_3d/live/shaderglass.rs, usr/share/mios/hyprland/patches/hyprland-screenshare-no-monitor.patch
import QtQuick
import Quickshell
import Quickshell.Wayland
ShellRoot {
    PanelWindow {
        anchors { top: true; left: true }
        implicitWidth: 400; implicitHeight: 60
        color: "transparent"; exclusiveZone: 0
        Row { Repeater { model: ToplevelManager.toplevels
            delegate: ScreencopyView { id: v; required property var modelData; property bool on: true
                width: 60; height: 40; captureSource: on ? modelData : null; live: true
                Timer { interval: 7; repeat: true; running: true; onTriggered: v.on = !v.on } } } }
    }
}
