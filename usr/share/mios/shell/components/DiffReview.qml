// AI-hint: Diff review overlay (ADR-0018, task_3213): the operator's desktop audit of the boot-cycle diffs accrued by
// mios-diff-accrue. Lists every accrued diff with its risk tier, shows the secret-redacted patch of the selected one,
// takes an approve / reject decision per diff and stages them for the image bake. It holds no policy of its own: the
// list, the patch and the staged manifest all come from `mios-diff-audit --json` (the same back-end as the terminal
// `mios diff audit`), so both surfaces decide over one ledger and write one manifest. Nothing is approved by default,
// a high-risk diff needs a second press to approve, and no decision leaves this window before "Stage".
// Opened by `quickshell ipc call diffreview open|toggle|close`; Escape closes it without staging.
// Lives outside the shell's config directory and is linked into it (usr/share/mios/quickshell/DiffReview.qml), where
// Theme, Glass and GlassSurface resolve: Quickshell resolves a component's neighbours from the path it is loaded by.
// AI-related: usr/libexec/mios/mios-diff-audit, usr/libexec/mios/ux/diff_auditor.py, usr/share/mios/quickshell/Config.qml, usr/share/mios/quickshell/GlassSurface.qml, usr/share/mios/quickshell/Theme.qml, src/mios-rs/mios-tests/src/units_and_boot/changes_and_git.rs
import QtQuick
import Quickshell as QS
import Quickshell.Io
import Quickshell.Wayland

QS.PanelWindow {
    id: review
    property QtObject theme: Theme {}
    property bool open: false
    // argv prefix of the back-end; every call appends its own arguments
    property var backend: ["/usr/libexec/mios/mios-diff-audit"]

    property var entries: []          // the ledger, in review order (high-risk first)
    property var decisions: ({})      // path -> "approved" | "rejected"; absent = pending
    property var staged: ({})         // the decisions the back-end holds (what "Stage" would change)
    property string selected: ""      // path whose patch is shown
    property string armed: ""         // high-risk path waiting for its second approve press
    property string patch: ""
    property string patchNote: ""
    property string status: ""
    property bool failed: false
    property bool busy: false
    property string waiting: ""       // the back-end call ("list" | "stage") whose answer has not arrived

    readonly property int approvedCount: count("approved")
    readonly property int rejectedCount: count("rejected")
    readonly property bool dirty: JSON.stringify(sorted(decisions)) !== JSON.stringify(sorted(staged))

    anchors { top: true; bottom: true; left: true; right: true }
    WlrLayershell.namespace: "mios-diff-review"
    WlrLayershell.layer: WlrLayer.Overlay
    WlrLayershell.keyboardFocus: open ? WlrKeyboardFocus.Exclusive : WlrKeyboardFocus.None
    exclusionMode: QS.ExclusionMode.Ignore
    visible: open
    color: "transparent"

    onOpenChanged: if (open) refresh()

    function count(state) {
        let n = 0
        for (const p in decisions) if (decisions[p] === state) n++
        return n
    }
    function sorted(map) {
        const out = {}
        Object.keys(map).sort().forEach(k => out[k] = map[k])
        return out
    }
    function paths(state) { return Object.keys(decisions).filter(p => decisions[p] === state).sort() }
    function riskOf(path) {
        for (const e of entries) if (e.path === path) return e.risk
        return ""
    }
    function riskColor(risk) { return risk === "high-risk" ? theme.error : risk === "safe" ? theme.success : theme.warning }
    function fail(text) { failed = true; status = text; busy = false; waiting = "" }
    // A back-end that ended (or never started) without an answer is a failure, not a wait.
    function ended(call) { Qt.callLater(() => { if (review.waiting === call) review.fail(call + ": no answer from " + review.backend[0]) }) }
    function parse(text, what) {
        try {
            const reply = JSON.parse(text)
            if (reply.status === "ok") return reply
            fail(what + ": " + (reply.error || "back-end error"))
        } catch (err) {
            fail(what + ": no answer from " + backend[0])
        }
        return null
    }

    function refresh() {
        if (lister.running) return
        failed = false; status = "Loading accrued diffs"; busy = true; armed = ""; waiting = "list"
        lister.command = backend.concat(["--list", "--json"])
        lister.running = true
    }
    function decide(path, state) {
        if (riskOf(path) === "") return   // not a ledger entry
        // A high-risk approval takes two presses on the same row; any other press disarms it.
        if (state === "approved" && riskOf(path) === "high-risk" && decisions[path] !== "approved" && armed !== path) {
            armed = path
            return
        }
        armed = ""
        const next = Object.assign({}, decisions)
        if (next[path] === state) delete next[path]
        else next[path] = state
        decisions = next
    }
    function approveSafe() {
        armed = ""
        const next = Object.assign({}, decisions)
        for (const e of entries) if (e.risk === "safe" && next[e.path] !== "rejected") next[e.path] = "approved"
        decisions = next
    }
    function select(path) {
        if (selected === path && !viewer.running) return
        selected = path; patch = ""; patchNote = "Loading patch"
        viewer.running = false
        viewer.command = backend.concat(["--show", path, "--json"])
        viewer.running = true
    }
    function stage() {
        if (stager.running || !dirty) return
        const approved = paths("approved"), rejected = paths("rejected")
        let argv = backend.concat(["--json"])
        if (approved.length === 0 && rejected.length === 0) argv.push("--reset")
        if (approved.length) argv = argv.concat(["--approve"], approved)
        if (rejected.length) argv = argv.concat(["--reject"], rejected)
        failed = false; status = "Staging"; busy = true; armed = ""; waiting = "stage"
        stager.command = argv
        stager.running = true
    }

    IpcHandler {
        target: "diffreview"
        function toggle(): void { review.open = !review.open }
        function open(): void { review.open = true }
        function close(): void { review.open = false }
    }

    Process {
        id: lister
        onRunningChanged: if (!running) review.ended("list")
        stdout: StdioCollector {
            onStreamFinished: {
                const reply = review.parse(text, "list")
                if (!reply) return
                review.waiting = ""
                const held = {}
                for (const e of reply.entries) if (e.audit_state === "approved" || e.audit_state === "rejected") held[e.path] = e.audit_state
                review.entries = reply.entries
                review.staged = held
                review.decisions = Object.assign({}, held)
                review.busy = false
                review.status = reply.entries.length ? "" : "No accrued diffs to review"
                if (reply.entries.length && !reply.entries.some(e => e.path === review.selected)) review.select(reply.entries[0].path)
            }
        }
    }
    Process {
        id: viewer
        onRunningChanged: if (!running) Qt.callLater(() => { if (review.patchNote === "Loading patch") review.patchNote = "No patch" })
        stdout: StdioCollector {
            onStreamFinished: {
                let reply = null
                try { reply = JSON.parse(text) } catch (err) {}
                if (!reply || reply.path !== review.selected) return
                review.patch = reply.available ? reply.patch : ""
                review.patchNote = reply.status !== "ok" ? (reply.error || "No patch")
                    : !reply.available ? "No patch to show: " + reply.reason
                    : reply.truncated ? "First " + reply.patch.split("\n").length + " of " + reply.total_lines + " lines" : ""
            }
        }
    }
    Process {
        id: stager
        onRunningChanged: if (!running) review.ended("stage")
        stdout: StdioCollector {
            onStreamFinished: {
                const reply = review.parse(text, "stage")
                if (!reply) return
                const m = reply.staged_manifest
                review.status = m ? m.total_approved + " approved, " + m.total_rejected + " rejected, " + m.total_pending + " pending staged"
                                  : "Staged decisions cleared"
                review.busy = false
                review.waiting = ""
                const note = review.status
                review.refresh()        // show what the back-end now holds, not what this window assumed
                review.status = note
            }
        }
    }

    // Scrim: a press outside the card does not dismiss a review in progress.
    Rectangle {
        anchors.fill: parent
        color: review.theme.withAlpha(review.theme.scrimColor, review.theme.scrimOpacity)
        MouseArea { anchors.fill: parent }

        GlassSurface {
            id: card
            anchors.centerIn: parent
            width: parent.width * review.theme.drawerWidthFraction
            height: parent.height * review.theme.drawerHeightFraction
            color: review.theme.withAlpha(Glass.fillHex, review.theme.notificationOpacity)
            focus: review.open
            Keys.onEscapePressed: review.open = false

            Text {
                id: title
                anchors.top: parent.top
                anchors.left: parent.left
                anchors.topMargin: Glass.panelPad
                anchors.leftMargin: Glass.panelPad
                text: "Accrued diffs"
                color: review.theme.fg
                font.family: review.theme.fontFamily
                font.pixelSize: review.theme.titleFontSize
                font.bold: true
            }
            Text {
                anchors.verticalCenter: title.verticalCenter
                anchors.left: title.right
                anchors.right: parent.right
                anchors.leftMargin: Glass.gap
                anchors.rightMargin: Glass.panelPad
                horizontalAlignment: Text.AlignRight
                elide: Text.ElideLeft
                text: review.status !== "" ? review.status
                    : review.entries.length + " accrued: " + review.approvedCount + " approved, " + review.rejectedCount + " rejected, "
                      + (review.entries.length - review.approvedCount - review.rejectedCount) + " pending" + (review.dirty ? " (not staged)" : "")
                color: review.failed ? review.theme.error : review.theme.subtle
                font.family: review.theme.fontFamily
                font.pixelSize: review.theme.fontSize
            }

            ListView {
                id: list
                anchors.top: title.bottom
                anchors.bottom: actions.top
                anchors.left: parent.left
                anchors.topMargin: Glass.gap
                anchors.bottomMargin: Glass.gap
                anchors.leftMargin: Glass.panelPad
                width: (parent.width - 2 * Glass.panelPad - Glass.gap) / 2
                clip: true
                spacing: Glass.inset
                boundsBehavior: Flickable.StopAtBounds
                model: review.entries
                delegate: GlassSurface {
                    id: row
                    required property var modelData
                    readonly property string path: modelData.path
                    readonly property string verdict: review.decisions[path] || "pending"
                    width: list.width
                    height: Glass.bar
                    color: review.selected === path ? review.theme.withAlpha(review.theme.accent, review.theme.selectionOpacity)
                         : rowHover.hovered ? review.theme.withAlpha(review.theme.accent, review.theme.hoverOpacity) : "transparent"
                    HoverHandler { id: rowHover }
                    TapHandler { onTapped: review.select(row.path) }

                    GlassSurface {
                        id: chip
                        anchors.left: parent.left
                        anchors.leftMargin: Glass.inset
                        anchors.verticalCenter: parent.verticalCenter
                        width: Glass.control
                        height: Glass.control
                        color: review.riskColor(row.modelData.risk)
                    }
                    Text {
                        anchors.left: chip.right
                        anchors.right: approve.left
                        anchors.leftMargin: Glass.gap
                        anchors.rightMargin: Glass.gap
                        anchors.verticalCenter: parent.verticalCenter
                        elide: Text.ElideMiddle
                        text: row.path
                        color: row.verdict === "rejected" ? review.theme.muted : review.theme.fg
                        font.family: review.theme.fontFamily
                        font.pixelSize: review.theme.fontSize
                        font.strikeout: row.verdict === "rejected"
                    }
                    GlassSurface {
                        id: approve
                        anchors.right: reject.left
                        anchors.rightMargin: Glass.inset
                        anchors.verticalCenter: parent.verticalCenter
                        width: approveLabel.implicitWidth + 2 * Glass.gap
                        height: Glass.control
                        color: row.verdict === "approved" ? review.theme.success
                             : review.armed === row.path ? review.theme.error : "transparent"
                        borderColor: review.theme.muted
                        hairline: row.verdict !== "approved" && review.armed !== row.path
                        Text {
                            id: approveLabel
                            anchors.centerIn: parent
                            text: review.armed === row.path ? "High-risk: confirm" : row.verdict === "approved" ? "Approved" : "Approve"
                            color: review.theme.fg
                            font.family: review.theme.fontFamily
                            font.pixelSize: review.theme.smallFontSize
                        }
                        TapHandler { onTapped: review.decide(row.path, "approved") }
                    }
                    GlassSurface {
                        id: reject
                        anchors.right: parent.right
                        anchors.rightMargin: Glass.inset
                        anchors.verticalCenter: parent.verticalCenter
                        width: rejectLabel.implicitWidth + 2 * Glass.gap
                        height: Glass.control
                        color: row.verdict === "rejected" ? review.theme.error : "transparent"
                        borderColor: review.theme.muted
                        hairline: row.verdict !== "rejected"
                        Text {
                            id: rejectLabel
                            anchors.centerIn: parent
                            text: row.verdict === "rejected" ? "Rejected" : "Reject"
                            color: review.theme.fg
                            font.family: review.theme.fontFamily
                            font.pixelSize: review.theme.smallFontSize
                        }
                        TapHandler { onTapped: review.decide(row.path, "rejected") }
                    }
                }
            }

            GlassSurface {
                id: pane
                anchors.top: list.top
                anchors.bottom: list.bottom
                anchors.left: list.right
                anchors.right: parent.right
                anchors.leftMargin: Glass.gap
                anchors.rightMargin: Glass.panelPad
                radius: Glass.inner(card.radius, Glass.panelPad)
                color: review.theme.withAlpha(review.theme.bg, review.theme.notificationOpacity)

                Text {
                    id: paneTitle
                    anchors.top: parent.top
                    anchors.left: parent.left
                    anchors.right: parent.right
                    anchors.margins: Glass.inset
                    elide: Text.ElideMiddle
                    text: review.selected === "" ? "Select a diff" : review.selected + (review.patchNote !== "" ? "  (" + review.patchNote + ")" : "")
                    color: review.theme.subtle
                    font.family: review.theme.fontFamily
                    font.pixelSize: review.theme.smallFontSize
                }
                Flickable {
                    anchors.top: paneTitle.bottom
                    anchors.bottom: parent.bottom
                    anchors.left: parent.left
                    anchors.right: parent.right
                    anchors.margins: Glass.inset
                    clip: true
                    contentWidth: patchText.implicitWidth
                    contentHeight: patchText.implicitHeight
                    boundsBehavior: Flickable.StopAtBounds
                    Text {
                        id: patchText
                        textFormat: Text.PlainText   // a patch is data: never rendered as markup
                        text: review.patch
                        color: review.theme.fg
                        font.family: review.theme.fontFamily
                        font.pixelSize: review.theme.fontSize
                    }
                }
            }

            Row {
                id: actions
                anchors.bottom: parent.bottom
                anchors.right: parent.right
                anchors.bottomMargin: Glass.panelPad
                anchors.rightMargin: Glass.panelPad
                spacing: Glass.gap
                Repeater {
                    model: [
                        { label: "Approve safe", run: "safe", on: review.entries.some(e => e.risk === "safe" && !review.decisions[e.path]) },
                        { label: "Reload", run: "reload", on: !review.busy },
                        { label: "Close", run: "close", on: true },
                        { label: "Stage", run: "stage", on: review.dirty && !review.busy }
                    ]
                    delegate: GlassSurface {
                        id: action
                        required property var modelData
                        width: actionLabel.implicitWidth + 2 * Glass.bar
                        height: Glass.bar
                        opacity: modelData.on ? 1 : review.theme.hoverOpacity
                        color: modelData.run === "stage" ? (actionHover.hovered && modelData.on ? review.theme.cursor : review.theme.accent)
                             : actionHover.hovered && modelData.on ? review.theme.outlineColor : "transparent"
                        borderColor: review.theme.muted
                        hairline: modelData.run !== "stage"
                        Text {
                            id: actionLabel
                            anchors.centerIn: parent
                            text: action.modelData.label
                            color: review.theme.fg
                            font.family: review.theme.fontFamily
                            font.pixelSize: review.theme.fontSize
                            font.bold: action.modelData.run === "stage"
                        }
                        HoverHandler { id: actionHover }
                        TapHandler {
                            onTapped: {
                                if (!action.modelData.on) return
                                if (action.modelData.run === "safe") review.approveSafe()
                                else if (action.modelData.run === "reload") review.refresh()
                                else if (action.modelData.run === "close") review.open = false
                                else review.stage()
                            }
                        }
                    }
                }
            }
        }
    }
}
