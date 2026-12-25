// AI-hint: Two expanded docks with real key presses, one Portal sign-in for both, and the search capsule's pixels. Prints one line per result.
// AI-related: src/mios-rs/mios-tests/src/dock_and_shell_qml/dock.rs, usr/share/mios/quickshell/DockExpanded.qml
import QtQuick
import QtQuick.Window
import QtTest
import Quickshell as QS

QS.ShellRoot {
    Theme { id: th }
    QtObject { id: stub; property var applications: []; property var starredApplications: []; function launch() {} }
    Window {
        id: win
        width: 500; height: 500; visible: true
        DockExpanded { id: a; property int closes: 0; anchors.fill: parent; theme: th; dockRoot: stub; open: true; focus: true; onCloseRequested: closes++ }
        TestCase {
            name: "dock"
            when: win.visible && a.visible && win2.visible && proof.visible
            function until(done) { for (let i = 0; i < 80 && !done(); i++) wait(50) }
            function press(name, key, section) {
                keyClick(key)
                until(() => a.section === section)
                wait(50)
                console.warn(name + " section=" + a.section + " chip=" + a.paneFocusIndex + " pane=" + a.pane + " closes=" + a.closes)
            }
            function test_1_keys() {
                wait(300)
                a.section = 2; wait(100)
                press("Tab", Qt.Key_Tab, 4)
                keyClick(Qt.Key_Right); press("Return", Qt.Key_Return, 4)
                keyClick(Qt.Key_Left); press("Space", Qt.Key_Space, 4)
                press("Escape", Qt.Key_Escape, 4)
                press("Down", Qt.Key_Down, 3)
                press("Tab again", Qt.Key_Tab, 0)
                press("Backtab", Qt.Key_Backtab, 3)
            }
            function test_2_login() {
                const portal = a.portalData, rows = () => a.paneItem.serviceRows.length + "+" + b.paneItem.serviceRows.length
                a.pane = "services"; b.pane = "services"
                until(() => a.paneItem && b.paneItem)
                console.warn("same portal=" + (portal === b.portalData) + " rows=" + rows())
                portal.login("wrong")
                until(() => portal.lastError !== "")
                console.warn("wrong password: signed in=" + b.portalData.authed + " rows=" + rows())
                portal.login("pw-dock-keys")
                until(() => rows() === "1+1")
                console.warn("right password: signed in=" + b.portalData.authed + " rows=" + rows())
                // The session ends while no Portal page is in view: nobody is asked until one is, and then once.
                const wait2 = () => wait(100), asked = []
                a.pane = "apps"; b.pane = "apps"
                portal.token = "gone"; portal.refresh()
                until(() => !portal.authed); wait2(); asked.push(PortalLogin.open)
                a.pane = "swarm"; until(() => PortalLogin.open); asked.push(PortalLogin.open)
                PortalLogin.close(); a.pane = "apps"; wait2(); a.pane = "services"; wait2(); asked.push(PortalLogin.open)
                console.warn("asked again=" + asked)
            }
            function test_3_capsule() {
                const image = grabImage(pill), alpha = (x, y) => image.alpha(x, y)
                console.warn("capsule " + image.width + "x" + image.height + " corner clear=" + (alpha(24, 0) < 40) + " top filled=" + (alpha(80, 2) > 220) + " side filled=" + (alpha(1, 35) > 100))
            }
            function cleanupTestCase() { quit.start() }
        }
        Timer { id: quit; interval: 50; onTriggered: Qt.quit() }
    }
    Window {
        id: win2
        x: 600; width: 500; height: 500; visible: true
        DockExpanded { id: b; anchors.fill: parent; theme: th; dockRoot: stub; open: true }
    }
    Window {
        id: proof
        x: 1200; width: 160; height: 70; visible: true; color: "transparent"
        GlassSurface { id: pill; anchors.fill: parent; radius: Glass.capsule(width, height); color: "red" }
    }
}
