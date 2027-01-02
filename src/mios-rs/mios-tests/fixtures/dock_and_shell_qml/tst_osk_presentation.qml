// AI-hint: Qt Quick test of OskPresentation, the presentation state of the on-screen keyboard.
import QtQuick
import QtTest
import "../../../../../usr/share/mios/quickshell" as MiOS

TestCase {
    name: "OskPresentation"
    when: true
    property var subject
    Component { id: candidate; MiOS.OskPresentation {} }
    SignalSpy { id: visibility; target: subject; signalName: "shownChanged" }

    function init() {
        subject = createTemporaryObject(candidate, this)
        verify(subject !== null)
        subject.local = true
        subject.physicalKeyboard = false
        subject.dockVisible = true
        visibility.clear()
    }
    function cleanup() { subject = null }

    function openAutomatic() {
        subject.fieldActive = true
        compare(subject.autoActive, true)
        compare(subject.shown, true)
        compare(subject.routeVisible, true)
    }
    function test_graceRetainsVisualButNotRoute() {
        openAutomatic()
        visibility.clear()
        subject.fieldActive = false
        compare(subject.shown, true)
        compare(subject.graceOnly, true)
        compare(subject.routeVisible, false)
        subject.independentDockVisible = true
        compare(subject.graceOnly, true)
        compare(subject.routeVisible, false)
        subject.independentDockVisible = false
        compare(visibility.count, 0)
        wait(75)
        compare(subject.shown, true)
        tryCompare(subject, "shown", false, 800)
        compare(subject.routeVisible, false)
        compare(visibility.count, 1)
    }
    function test_reacquireWithoutFlicker() {
        openAutomatic()
        visibility.clear()
        subject.fieldActive = false
        compare(subject.routeVisible, false)
        wait(70)
        subject.fieldActive = true
        compare(subject.shown, true)
        compare(subject.routeVisible, true)
        wait(300)
        compare(subject.shown, true)
        compare(visibility.count, 0)
    }
    function test_explicitDismissalImmediate() {
        openAutomatic()
        subject.fieldActive = false
        compare(subject.graceOnly, true)
        subject.dismissed = true
        compare(subject.shown, false)
        compare(subject.routeVisible, false)
        compare(subject.graceOnly, false)
    }
    function test_dismissedWhileTheFieldKeepsFocus() {
        openAutomatic()
        subject.dismissed = true
        compare(subject.shown, false)
        compare(subject.routeVisible, false)
        subject.dismissed = false
        compare(subject.routeVisible, true)
    }
    function test_hiddenDockOrDisabledKeyboardTakesNoInput() {
        openAutomatic()
        subject.dockVisible = false
        compare(subject.routeVisible, false)
        subject.dockVisible = true
        subject.manual = true
        subject.enabled = false
        compare(subject.shown, false)
        compare(subject.routeVisible, false)
    }
    function test_physicalKeyboardAttachImmediate() {
        openAutomatic()
        subject.fieldActive = false
        subject.physicalKeyboard = true
        compare(subject.shown, false)
        compare(subject.routeVisible, false)
        compare(subject.graceOnly, false)
    }
    function test_unknownHardwareAndLocalLossImmediate() {
        openAutomatic()
        subject.physicalKeyboard = null
        compare(subject.shown, false)
        compare(subject.routeVisible, false)
        subject.physicalKeyboard = false
        openAutomatic()
        subject.local = false
        compare(subject.shown, false)
        compare(subject.routeVisible, false)
    }
    function test_manualAndIndependentMobileAreNotAutomatic() {
        subject.physicalKeyboard = true
        subject.manual = true
        compare(subject.shown, true)
        compare(subject.routeVisible, true)
        subject.manual = false
        compare(subject.routeVisible, false)
        subject.independentDockVisible = true
        compare(subject.shown, false)
        compare(subject.routeVisible, true)
        subject.local = false
        compare(subject.routeVisible, false)
    }
    function test_autoDisableImmediate() {
        openAutomatic()
        subject.fieldActive = false
        subject.autoEnabled = false
        compare(subject.shown, false)
        compare(subject.routeVisible, false)
    }
}
