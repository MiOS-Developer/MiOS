// AI-hint: Presentation state of the on-screen keyboard: keeps the dock geometry through short focus changes.
// Presentation only: preserve the dock geometry through short focus transitions.
// Native IM and accessibility evidence are never latched for input routing.
import QtQuick

QtObject {
    id: state
    property bool enabled: true
    property bool autoEnabled: true
    property bool local: false
    property var physicalKeyboard: null
    property bool fieldActive: false
    property bool manual: false
    property bool dismissed: false
    property bool dockVisible: false
    property bool independentDockVisible: false
    property int hideGraceMs: 250

    readonly property bool autoEligible: enabled && autoEnabled && local && physicalKeyboard === false
    readonly property bool autoActive: autoEligible && fieldActive
    property bool autoPresented: false
    // The latch is presentation only. Invalid eligibility/dismissal hides
    // synchronously, without waiting for the Timer or dock animation.
    readonly property bool shown: enabled && local
        && (manual || (!dismissed && (autoActive || (autoEligible && autoPresented))))
    readonly property bool graceOnly: shown && !manual && !autoActive

    // Native bridge receives actual keyboard visibility only while routing
    // is admissible. Mobile per-output manual toggles retain their own
    // existing exact-target admission (a dock can be independently visible).
    readonly property bool routeVisible: enabled && local && dockVisible && !graceOnly
        && (manual || (autoActive && !dismissed) || independentDockVisible)

    function updatePresentation() {
        if (!autoEligible || dismissed || manual) {
            hideTimer.stop()
            autoPresented = false
        } else if (autoActive) {
            hideTimer.stop()
            autoPresented = true
        } else if (autoPresented && !hideTimer.running) {
            hideTimer.restart()
        }
    }
    property Timer hideTimer: Timer {
        interval: Math.max(0, Math.min(1000, state.hideGraceMs))
        repeat: false
        onTriggered: state.autoPresented = false
    }
    onAutoEligibleChanged: updatePresentation()
    onAutoActiveChanged: updatePresentation()
    onDismissedChanged: updatePresentation()
    onManualChanged: updatePresentation()
    Component.onCompleted: updatePresentation()
}
