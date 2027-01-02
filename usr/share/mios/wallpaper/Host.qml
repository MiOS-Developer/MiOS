// AI-hint: Native GPU host for the canonical MiOS living wallpaper (renderer = "native"): one layer-shell background
//          per-output MeshGradient with a shared wall clock. miosd's wallpaper_fps is an upper bound (W),
//          independent of the display mode. The frame-rate planner budgets animation from the authored
//          phase speed. This host schedules no recurring field work for a settled zero-speed or remote still.
//          Input from mios-wallpaperd: a0..a15 w0..w15 bg fg mode fps speed intro dpr sim n nsim rfps ctl.
//          Deterministic captures (t0 steps capture quit ref) bypass all live scheduling.
//          Each admitted callback advances the field just before scene sync. The timer fallback shares the
//          one-step-in-flight guard. No pixel readback, per-frame IPC, refresh switch or display resize.
//          See usr/share/doc/mios/framerate.md and src/mios-rs/mios-tests/src/hyprland_and_3d/wallpaper.rs.
// AI-related: usr/share/mios/wallpaper/MeshGradient.qml, usr/share/mios/wallpaper/WebHost.qml, tools/native/mios-wallpaperd, [theme.wallpaper]
import QtQuick
import QtQml.Models
import org.kde.layershell as LayerShell

QtObject {
    id: host
    readonly property string wallpaperUrl: Qt.application.arguments[Qt.application.arguments.length - 1]

    // ---- the shared parameter contract with living-wallpaper.html (defaults == the HTML's defaults) ----
    readonly property var query: {
        const out = {}
        const q = wallpaperUrl.indexOf("?")
        if (q < 0)
            return out
        for (const part of wallpaperUrl.substring(q + 1).split("&")) {
            const eq = part.indexOf("=")
            if (eq > 0)
                out[decodeURIComponent(part.substring(0, eq))] = decodeURIComponent(part.substring(eq + 1))
        }
        return out
    }
    readonly property var defaultPalette: ["282262", "DC271B", "3E7765", "F35C15", "1A407F", "734F39", "B7C9D7", "E7DFD3",
                                            "948E8E", "FF6B5C", "5FAA8E", "FF8540", "3D6BA8", "9D7660", "E0E0E0", "FFFFFF"]
    readonly property var defaultWeights: [1.00, 0.30, 0.60, 0.55, 0.85, 0.35, 0.70, 0.95, 0.55, 0.22, 0.30, 0.28, 0.45, 0.22, 0.55, 0.18]
    function num(key, def, lo, hi) {
        const v = parseFloat(query[key])
        return isNaN(v) ? def : Math.max(lo, Math.min(hi, v))
    }
    function rgb(hex, def) {
        let h = String(hex || def || "").replace(/^#/, "")
        if (h.length === 3)
            h = h[0] + h[0] + h[1] + h[1] + h[2] + h[2]
        const c = [0, 2, 4].map(i => parseInt(h.substr(i, 2), 16) / 255)
        return c.map(x => isNaN(x) ? 0 : x)
    }
    readonly property var colors: {
        const out = []
        for (let i = 0; i < 16; i++) {
            const c = rgb(query["a" + i], defaultPalette[i])
            out.push(Qt.vector4d(c[0], c[1], c[2], num("w" + i, defaultWeights[i], 0, 1)))
        }
        return out
    }
    readonly property vector4d bg: {
        const c = rgb(query["bg"] || query["a0"], defaultPalette[0])
        return Qt.vector4d(c[0], c[1], c[2], 1)
    }
    // New supervisors pass the resolved SSOT value in the same URL. The
    // exact canonical file fallback supports a live data-only update on the
    // existing supervisor. Never use monitor SDR brightness as a driver.
    property real hdrExposure: num("hdrExposure", 1.0, 0.5, 4.0)
    function readHdrExposure() {
        if (query["hdrExposure"] !== undefined) return
        const xhr = new XMLHttpRequest()
        xhr.onreadystatechange = function () {
            if (xhr.readyState !== XMLHttpRequest.DONE) return
            let section = ""
            for (const line of xhr.responseText.split("\n")) {
                const h = line.match(/^\s*\[([^\]]+)\]\s*(?:#.*)?$/)
                if (h) { section = h[1]; continue }
                if (section !== "theme.wallpaper") continue
                const m = line.match(/^\s*hdr_exposure\s*=\s*([0-9]+(?:\.[0-9]+)?)\s*(?:#.*)?$/)
                if (m) {
                    const v = Number(m[1])
                    if (v >= 0.5 && v <= 4.0) host.hdrExposure = v
                    return
                }
            }
        }
        xhr.open("GET", "file:///usr/share/mios/mios.toml")
        xhr.send()
    }
    onHdrExposureChanged: console.info("mios-wallpaper: HDR diffuse exposure", hdrExposure)
    Component.onCompleted: {
        console.info("mios-wallpaper: HDR diffuse exposure", hdrExposure)
        readHdrExposure()
        syncScreens(Qt.application.screens)
    }
    readonly property real dark: (query["mode"] || "dark").toLowerCase() === "light" ? 0 : 1
    readonly property real refFps: num("ref", num("fps", 30, 1, 240), 1, 240)
    readonly property real launchFps: num("fps", 30, 1, 240)
    property real fps: launchFps
    readonly property real remoteFps: num("rfps", 0, 0, 240)
    readonly property string ctl: query["ctl"] || ""
    readonly property real speed: num("speed", 0.40, 0, 10)
    readonly property real introMs: num("intro", 3500, 0, 60000)
    readonly property real dprCap: num("dpr", 1.5, 0.25, 8)
    readonly property real refSimScale: num("sim", 0.6, 0.05, 2)
    readonly property int emitters: Math.round(num("n", 24, 1, 24))   // the SIM shader unrolls a constant 24-emitter loop
    readonly property real simScale: num("nsim", 0.25, 0.02, 2)
    // Deterministic mode (tests): fixed steps t = t0 + k * speed / fps, then optional capture + quit.
    readonly property real t0: num("t0", 0, 0, 1e7)
    readonly property int fixedSteps: Math.round(num("steps", 0, 0, 1e6))
    readonly property string capture: query["capture"] || ""
    readonly property bool quitAfter: query["quit"] === "1"

    // ---- idle-output throttling: pause frames while unmapped/suspended without stopping the host ----
    readonly property bool appSuspended: Qt.application.state === Qt.ApplicationSuspended
        || Qt.application.state === Qt.ApplicationHidden
    property int activeOutputs: 0
    readonly property bool hasActiveOutput: Qt.application.screens.length > 0 && host.activeOutputs > 0 && !host.appSuspended
    function setOutputActive(wasActive, nowActive) {
        if (wasActive === nowActive)
            return
        host.activeOutputs = Math.max(0, host.activeOutputs + (nowActive ? 1 : -1))
    }

    // ---- ONE clock for every output ----
    readonly property double startedMs: Date.now()
    property int captured: 0
    function simTime() { return t0 + (Date.now() - startedMs) / 1000 * speed }

    // ---- compositor pacing: one step per presented frame while the compositor releases frames at W ----
    property bool pacedByCompositor: false        // the state file's wallpaper_paced

    // ---- the live wallpaper rate W from miosd framerate's state file (needs QML_XHR_ALLOW_FILE_READ=1) ----
    function applyRate(text) {
        let state = null
        try { state = JSON.parse(text) } catch (e) {}
        const w = state && state.wallpaper_fps
        const known = typeof w === "number" && Number.isFinite(w) && w >= 0
        // Missing or invalid state restores the launch rate (including the device-class cap).
        // Unlocked startup has no output maximum yet, so retain the last valid ceiling.
        const next = known ? (w === 0 ? host.fps : Math.max(1, Math.min(240, Math.round(w)))) : host.launchFps
        if (next !== host.fps) {
            console.info("mios-wallpaper: step rate", host.fps, "->", next, "(reference", host.refFps + ")")
            host.fps = next
        }
        const paced = known && w > 0 && state.wallpaper_paced === true
        if (paced !== host.pacedByCompositor) {
            console.info("mios-wallpaper: compositor pacing", paced ? "on" : "off")
            host.pacedByCompositor = paced
        }
    }
    // Coverage may clear between polls. Recheck once on an early callback, coalesced across
    // outputs. A missing hook must never turn this into a per-frame file read.
    property bool reading: false
    property bool rechecked: false
    function readRate() {
        if (reading || !ctl)
            return
        reading = true
        const xhr = new XMLHttpRequest()
        xhr.onreadystatechange = function () {
            if (xhr.readyState !== XMLHttpRequest.DONE)
                return
            host.reading = false
            host.applyRate(xhr.responseText)
        }
        xhr.open("GET", "file://" + host.ctl)
        xhr.send()
    }
    property Timer rateWatch: Timer {
        interval: 1000
        repeat: true
        running: host.ctl !== "" && host.fixedSteps === 0 && host.hasActiveOutput
        triggeredOnStart: true
        onTriggered: {
            host.rechecked = false
            host.readRate()
        }
    }

    // Qt reuses screen-info objects by list index. Match by the output name captured on
    // attachment, then refresh its reference if a lower index disappeared. Binding the
    // Instantiator directly to the list would recreate every settled layer on hotplug.
    property ListModel outputs: ListModel {}
    function syncScreens(screens) {
        const added = Array.from(screens)
        let i = 0
        while (i < outputs.count) {
            const row = outputs.get(i)
            const at = added.findIndex(screen => screen.name === row.outputName)
            if (at < 0) {
                outputs.remove(i)
                continue
            }
            const screen = added.splice(at, 1)[0]
            if (row.displayRef !== screen)
                outputs.setProperty(i, "displayRef", screen)
            i++
        }
        for (const screen of added)
            outputs.append({outputName: screen.name, displayRef: screen})
    }
    property Connections displayWatcher: Connections {
        target: Qt.application
        function onScreensChanged() { host.syncScreens(Qt.application.screens) }
    }
    property Instantiator backgrounds: Instantiator {
        model: host.outputs
        delegate: Window {
            id: win
            required property var displayRef
            // Use the window's own QScreen for geometry. Qt reassigns the list wrappers
            // before it signals a removal, including the wrapper for the surviving output.
            readonly property var modelData: win.screen
            // Shown only after the screen is assigned (see WebHost.qml for the LayerShellQt output rules).
            visible: false
            x: modelData.virtualX
            y: modelData.virtualY
            readonly property bool bridgeAvailable: typeof hdrBridge !== "undefined"
            property bool hdrPending: false
            property bool hdrReady: false
            property bool hdrLinear: false
            property real hdrReference: 0
            property real hdrPeak: 0
            readonly property bool outputActive: win.visible
                && win.visibility !== Window.Hidden
                && win.visibility !== Window.Minimized
                && win.width > 0 && win.height > 0
                && win.modelData !== null && win.modelData !== undefined
            // A held image has no rate to negotiate. Stop polling the state file when
            // the last output settles. A resize or a new output restarts the watcher.
            readonly property bool needsRate: outputActive && (!hold || warming)
            property bool countedActive: false
            function syncOutputActive() {
                const next = win.needsRate
                if (next === win.countedActive)
                    return
                host.setOutputActive(win.countedActive, next)
                win.countedActive = next
            }
            onNeedsRateChanged: win.syncOutputActive()
            onOutputActiveChanged: if (win.outputActive && win.ready && win.hold) win.settle()
            Component.onCompleted: {
                win.screen = win.displayRef
                win.hdrPending = win.bridgeAvailable && (typeof hdrBridge.prepareExtended === "function" ? hdrBridge.prepareExtended(win) : hdrBridge.prepare(win))
                win.visible = true
                win.syncOutputActive()
                win.ready = true
                win.settle()
            }
            Component.onDestruction: {
                if (win.countedActive) {
                    host.setOutputActive(true, false)
                    win.countedActive = false
                }
            }
            // Keep content black until actual swapchain format and output
            // metadata are confirmed by the native bridge. Original legacy
            // qml runner never supplies hdrBridge and is unaltered SDR.
            Connections {
                target: win.bridgeAvailable ? hdrBridge : null
                ignoreUnknownSignals: true
                function onLinearReady(candidate) {
                    if (candidate === win && win.hdrPending) win.hdrLinear = true
                }
                function onSwapchainChecked(candidate, ok, reference, peak) {
                    if (candidate !== win || !win.hdrPending) return
                    if (ok) {
                        win.hdrReference = reference
                        win.hdrPeak = peak
                        win.hdrReady = true
                    } else {
                        hdrBridge.fallback(win)
                    }
                    win.hdrPending = false
                }
                function onMetadataRechecked(candidate, valid) {
                    if (candidate !== win || !win.hdrReady || valid) return
                    win.hdrPending = true
                    hdrBridge.fallback(win)
                    win.hdrReady = false
                    win.hdrPending = false
                }
            }
            Timer {
                interval: 5000
                repeat: true
                running: win.hdrReady
                onTriggered: hdrBridge.revalidate(win, win.hdrReference, win.hdrPeak)
            }
            Timer {
                interval: 3000
                running: win.hdrPending
                onTriggered: {
                    hdrBridge.fallback(win)
                    win.hdrPending = false
                }
            }
            width: modelData.width
            height: modelData.height
            color: "black"
            flags: Qt.FramelessWindowHint | Qt.WindowTransparentForInput
            LayerShell.Window.wantsToBeOnActiveScreen: false
            LayerShell.Window.scope: "mios-wallpaper"
            LayerShell.Window.layer: LayerShell.Window.LayerBackground
            LayerShell.Window.anchors: LayerShell.Window.AnchorTop | LayerShell.Window.AnchorBottom | LayerShell.Window.AnchorLeft | LayerShell.Window.AnchorRight
            LayerShell.Window.exclusionZone: -1
            LayerShell.Window.keyboardInteractivity: LayerShell.Window.KeyboardInteractivityNone

            readonly property double shownMs: Date.now()
            property int k: 0

            MeshGradient {
                id: ocean
                anchors.fill: parent
                visible: !win.hdrPending
                hdrEnabled: win.hdrReady
                hdrLinear: win.hdrLinear
                hdrReferenceNits: win.hdrReference
                hdrPeakNits: win.hdrPeak
                hdrExposure: host.hdrExposure
                colors: host.colors
                bg: host.bg
                dark: host.dark
                fps: host.launchFps
                refFps: host.refFps
                emitters: host.emitters
                dprCap: host.dprCap
                refSimScale: host.refSimScale
                simScale: host.simScale
                dpr: win.devicePixelRatio
                intro: 1
                onStepCompleted: {
                    if (host.fixedSteps > 0)
                        win.fixedStep()
                    else if (win.waiting)
                        win.wake()
                }
            }
            // A HEADLESS output alongside a local one must still honor the remote bandwidth policy.
            readonly property bool remote: !!modelData && String(modelData.name).startsWith("HEADLESS-")
            property bool ready: false
            property bool warming: true
            readonly property bool remoteStill: remote && host.remoteFps === 0
            readonly property bool hold: remoteStill || host.speed === 0
            readonly property real rate: remote ? Math.min(host.fps, remoteStill ? 5 : host.remoteFps) : host.fps
            readonly property bool running: ready && host.fixedSteps === 0 && host.hasActiveOutput &&
                win.needsRate && !win.hdrPending
            readonly property bool negotiated: host.pacedByCompositor && !remote
            readonly property bool callbacks: negotiated && !pacedRefused
            property bool pacedRefused: false
            onNegotiatedChanged: pacedRefused = false
            property double lastMs: 0
            property double dueMs: 0
            property bool waiting: false
            property int pacedSteps: 0
            function settle() {
                if (!ready || host.fixedSteps > 0)
                    return
                settled.stop()
                warming = true
                reschedule()
            }
            // Keep the original one-second field warm-up after the spill. A resize rewarms this output only.
            property Timer settled: Timer {
                interval: host.introMs + 1000
                onTriggered: win.warming = false
            }
            function reschedule() {
                if (!ready || host.fixedSteps > 0)
                    return
                clock.stop()
                pacedSteps = 0
                waiting = false
                lastMs = dueMs = 0
                if (running)
                    Qt.callLater(win.wake)
                else if (warming)
                    settled.stop()
            }
            onRunningChanged: reschedule()
            onRateChanged: reschedule()
            onCallbacksChanged: reschedule()

            property Timer clock: Timer {
                onTriggered: win.wake()
            }
            function wake() {
                if (!running)
                    return
                waiting = false
                if (callbacks)
                    win.update()
                else
                    advance()
            }
            function arm(delay) {
                clock.interval = Math.max(1, Math.ceil(delay))
                clock.restart()
            }
            function advance() {
                if (!running)
                    return
                // One outstanding field update per output, including software Virtual-* renderers.
                if (ocean.requested) {
                    waiting = true
                    return
                }
                const now = Date.now()
                const period = 1000 / rate
                const dt = now - lastMs
                // An unsolicited sync (including the recursive layer's follow-up) isn't new content.
                // Allow normal callback jitter, never a burst when a compositor loses its hook.
                const early = callbacks ? period / 3 : 0
                if (dt >= 0 && (dueMs - now > early || dt < period * 2 / 3)) {
                    if (callbacks && !host.rechecked) {
                        host.rechecked = true
                        host.readRate()
                    }
                    arm(Math.max(dueMs - now, period * 2 / 3 - dt))
                    return
                }
                // Drop missed deadlines. Do not replay or integrate an entire pause after a stall.
                clock.stop()
                dueMs = !lastMs || dt < 0 || now - dueMs >= period ? now + period : dueMs + period
                // Model elapsed time, including a slower coverage cap, without integrating an unbounded gap.
                ocean.fps = lastMs && dt > 0 ? Math.max(1, 1000 / dt) : rate
                if (hold && warming && !settled.running)
                    settled.start()
                lastMs = now
                ocean.intro = host.introMs > 0 ? Math.min(1, (now - win.shownMs) / host.introMs) : 1
                ocean.step(host.simTime())
                if (callbacks) {
                    win.update()
                } else {
                    arm(dueMs - now)
                }
            }
            onAfterAnimating: {
                if (!win.callbacks || !win.running)
                    return
                win.pacedSteps++
                win.advance()
            }
            // Refuse a broken hook only on the affected output. Retry after a compositor reload.
            property Timer pacedRetry: Timer {
                interval: 20000
                onTriggered: win.pacedRefused = false
            }
            function refusePacing(observed) {
                console.warn("mios-wallpaper: ineffective pacing", modelData.name, observed, "callbacks/s, expected", rate)
                pacedRefused = true
                pacedRetry.restart()
            }
            property Timer pacedCheck: Timer {
                interval: 2000
                repeat: true
                running: win.callbacks && win.running
                onRunningChanged: win.pacedSteps = 0
                onTriggered: {
                    const rate = win.pacedSteps / 2
                    win.pacedSteps = 0
                    if (rate > host.fps * 1.5 + 2)
                        win.refusePacing(rate)
                }
            }
            function fixedStep() {
                if (win.k >= host.fixedSteps) {
                    if (win.k === host.fixedSteps) {
                        win.k++
                        win.finish()
                    }
                    return
                }
                win.k++
                ocean.intro = host.introMs > 0 ? Math.min(1, win.k * (1000 / host.fps) / host.introMs) : 1
                ocean.step(host.t0 + win.k * host.speed / host.fps)
            }
            function finish() {
                if (host.capture === "") {
                    host.captured++
                    return
                }
                const name = host.capture + "-" + String(win.modelData.name).replace(/[^A-Za-z0-9_.-]/g, "_") + ".png"
                ocean.grabToImage(function (result) {
                    console.info("mios-wallpaper: captured", name, result.saveToFile(name))
                    host.captured++
                    if (host.quitAfter && host.captured >= Qt.application.screens.length)
                        Qt.quit()
                })
            }
            onWidthChanged: settle()
            onHeightChanged: settle()
            onDevicePixelRatioChanged: settle()
            onVisibleChanged: if (visible && !hdrPending && host.fixedSteps > 0) fixedStartTimer.start()
            onHdrPendingChanged: {
                if (!hdrPending && visible && host.fixedSteps > 0)
                    fixedStartTimer.start()
                else if (!hdrPending)
                    settle()
            }
            property Timer fixedStartTimer: Timer { interval: 200; onTriggered: win.fixedStep() }
        }
    }
}
