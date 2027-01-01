// AI-hint: The MiOS power profiles ([desktop.topbar] power_profiles), shared by every output's panel: which one is active and how to choose one. power-saver, balanced and performance are the desktop power modes that etc/tuned/ppd.conf maps to the mios-host* TuneD profiles; gaming is performance plus a GameMode request.
// AI-related: usr/share/mios/quickshell/PanelWindow.qml, usr/share/mios/mios.toml [desktop.topbar] [host.tuning.profiles], etc/tuned/ppd.conf, src/mios-rs/mios-tests/src/units_and_boot/performance.rs
pragma Singleton
import QtQuick
import Quickshell
import Quickshell.Io
import Quickshell.Services.UPower

Singleton {
    id: root
    readonly property var modes: ({ "power-saver": PowerProfile.PowerSaver, "balanced": PowerProfile.Balanced,
                                    "performance": PowerProfile.Performance, "gaming": PowerProfile.Performance })
    readonly property string mode: Object.keys(modes).find(k => modes[k] === PowerProfiles.profile) || ""
    readonly property string active: game.running ? "gaming" : mode
    property string next: ""   // the mode to select once GameMode has ended
    function select(name) {
        if (game.running && name !== "gaming") {
            if (!next) game.signal(2)
            next = name
            return
        }
        PowerProfiles.profile = modes[name]
        game.running = name === "gaming"
    }
    onModeChanged: if (game.running && mode !== "performance") select(mode)   // chosen elsewhere, such as in GNOME Settings
    // GameMode counts this process as a running game. SIGINT makes it say that the game has ended; the panel's own end sends it too.
    Process {
        id: game
        command: ["setpriv", "--pdeathsig", "INT", "gamemoded", "-r"]
        onExited: {
            const name = root.next || root.mode
            root.next = ""
            // GameMode has put back the CPU governor that it found, so the profile must be applied again.
            if (name !== root.mode) PowerProfiles.profile = root.modes[name]
            else Quickshell.execDetached(["sh", "-c", 'exec tuned-adm profile "$(cat /etc/tuned/active_profile)"'])
        }
    }
}
