// AI-hint: Shows the real wallpaper, pretends that its only screen was added a second time and removed again, and says so when the settled first window was kept.
// AI-related: src/mios-rs/mios-tests/src/hyprland_and_3d/wallpaper.rs, usr/share/mios/wallpaper/Host.qml
import QtQuick
import "../../../usr/share/mios/wallpaper" as Wallpaper

Wallpaper.Host {
    id: probe
    property Timer verify: Timer {
        interval: 2400
        running: true
        onTriggered: {
            const screens = Array.from(Qt.application.screens)
            const first = probe.backgrounds.objectAt(0)
            if (!first || first.warming || screens.length !== 1)
                return
            probe.syncScreens(screens.concat(screens))
            if (probe.backgrounds.count !== 2 || probe.backgrounds.objectAt(0) !== first)
                return
            probe.syncScreens(screens)
            if (probe.backgrounds.count === 1 && probe.backgrounds.objectAt(0) === first && !first.warming)
                console.info("settled wallpaper retained")
            Qt.quit()
        }
    }
}
