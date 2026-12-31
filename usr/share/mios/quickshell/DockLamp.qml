// AI-hint: Magic-lamp dock bridge (lamp-contract.md): publishes per-output dock geometry, icon rects and minimized
// window rects to $XDG_RUNTIME_DIR/mios-dock-icons.json (in-process atomic temp+rename, throttled <= 30 writes/s, no
// process per write), records pending dock launches to $XDG_RUNTIME_DIR/mios-lamp-launch.json (10 s prune, atomic,
// synchronous) before spawning so the mios-wobbly lamp plugin animates new windows out of their dock icon, reads each
// minimized window's origin output from the plugin's $XDG_RUNTIME_DIR/mios-lamp-minimized.json (inotify), tracks
// windows on special:minimized, and routes
// dock minimize/restore actions through the feature-detected hl.plugin.mios_lamp dispatchers with plain workspace-move
// fallback when the plugin is not loaded.
// AI-related: usr/share/mios/quickshell/Sidebar.qml, usr/share/mios/hyprland/plugins/mios-wobbly/lamp.cpp,
// usr/share/mios/hyprland/plugins/mios-wobbly/lampmath.hpp, usr/share/mios/mios.toml [desktop.hyprland.lamp],
// /home/mios/mios-desktop-work-1/lamp-contract.md, tests/test-mios-lamp.py,
// usr/lib/mios/agent-pipe/mios_pipe/dock_pins.py, tests/test-dock-pins-sync.py
pragma Singleton
import QtQuick
import Quickshell
import Quickshell.Hyprland
import Quickshell.Io

Singleton {
    id: lamp

    readonly property string runtimeDir: Quickshell.env("XDG_RUNTIME_DIR") || "/run/user/1000"
    readonly property string dockFile: Quickshell.env("MIOS_DOCK_ICONS_JSON") || (runtimeDir + "/mios-dock-icons.json")
    readonly property string launchFile: Quickshell.env("MIOS_LAMP_LAUNCH_JSON") || (runtimeDir + "/mios-lamp-launch.json")
    readonly property string minimizedFile: Quickshell.env("MIOS_LAMP_MINIMIZED_JSON") || (runtimeDir + "/mios-lamp-minimized.json")
    readonly property string minimizedWorkspace: Quickshell.env("MIOS_MINIMIZED_WORKSPACE") || "special:minimized"
    readonly property string prefsFile: Quickshell.env("MIOS_DOCK_PREFS_JSON")
        || ((Quickshell.env("XDG_CONFIG_HOME") || ((Quickshell.env("HOME") || "/home/mios") + "/.config")) + "/mios/dock-prefs.json")

    // ---- Pin / Star / Favourite & Reorganize persistence -----------------------------------------------------------
    // Layout profiles refer to stable control names. Geometry, transient windows and
    // device data never enter preferences. Pins keep their existing sync protocol.
    readonly property var layoutSchema: ({
        hud: [["fps", "brightness", "sound", "network", "workspaces", "sysmon"],
              ["clock", "date"], ["batteries", "remote", "settings", "power", "notifications"]],
        dock: [["drawer", "keyboard", "provision"], ["pins", "running"], ["minimized"]]
    })
    function checkBands(value, schema) {
        if (!Array.isArray(value) || value.length !== schema.length) return null
        const remaining = new Set([].concat(...schema))
        const result = []
        for (const band of value) {
            if (!Array.isArray(band)) return null
            const row = []
            for (const key of band) {
                if (typeof key !== "string" || !remaining.delete(key)) return null
                row.push(key)
            }
            result.push(row)
        }
        return remaining.size === 0 ? result : null
    }
    function checkedLayout(value) {
        if (!value || value.version !== 1) return null
        const hud = checkBands(value.hud, layoutSchema.hud)
        const dock = checkBands(value.dock, layoutSchema.dock)
        return hud && dock ? {version:1, hud:hud, dock:dock} : null
    }
    readonly property var layoutDefaults: {
        const source = DockConfig.sub("layout")
        return { version:1, hud:checkBands(source.hud, layoutSchema.hud) || layoutSchema.hud,
            dock:checkBands(source.dock, layoutSchema.dock) || layoutSchema.dock }
    }
    property var userLayout: null
    readonly property var savedLayout: userLayout || layoutDefaults
    property QtObject layoutOwner: null
    property var trialLayout: null
    readonly property var activeLayout: layoutOwner && trialLayout ? trialLayout : savedLayout
    function previewLayout(owner, layout, pins, seed, move) {
        if (!owner || pendingLayout || (layoutOwner && layoutOwner !== owner)) return false
        const next = checkedLayout(layout)
        if (!next || !checkBands([pins], [seed])) return false
        layoutOwner = owner
        trialLayout = {version:1, hud:next.hud, dock:next.dock, pins:pins.slice(), seed:seed.slice(), move:move || null}
        return true
    }
    function endLayout(owner) {
        if (layoutOwner !== owner) return
        trialLayout = null
        layoutOwner = null
    }
    function displayedPins(defaultPins) {
        const real = effectivePinned(defaultPins)
        if (!layoutOwner || !trialLayout || !samePins(real, trialLayout.seed)) return real
        return trialLayout.pins
    }
    // The existing preferences writer is the only writer. Keep the draft private
    // until its atomic replacement succeeds. An unsuccessful save stays editable.
    property var pendingLayout: null
    readonly property bool layoutBusy: !prefsReady || !!pendingLayout || prefsWriter.running
        || queuedPrefsJson !== "" || !!pinsRequest || reorderMode
    signal layoutSaved(var owner, bool success)
    function applyLayout(owner, defaultPins) {
        if (layoutBusy || !owner || layoutOwner !== owner || !trialLayout) return false
        const next = checkedLayout(trialLayout)
        const live = effectivePinned(defaultPins)
        if (!next || !samePins(live, trialLayout.seed) || !checkBands([trialLayout.pins], [live])) return false
        const reordered = !samePins(trialLayout.pins, live)
        if (!reordered && samePins(next, savedLayout)) {
            endLayout(owner)
            layoutSaved(owner, true)
            return true
        }
        pendingLayout = {owner:owner, layout:samePins(next, layoutDefaults) ? null : next,
            seed:customPinned, pins:reordered ? trialLayout.pins.slice() : customPinned, reordered:reordered}
        prefsWriter.payload = prefsPayload(pendingLayout)
        prefsWriter.running = true
        return true
    }
    function finishLayoutWrite(ok) {
        const pending = pendingLayout
        if (!pending) return
        if (ok) {
            userLayout = pending.layout
            if (pending.reordered && samePins(customPinned, pending.seed)) {
                customPinned = pending.pins
                pinsUnsent = true
                if (pinsTimer.running) pinsSoon.restart()
            }
            endLayout(pending.owner)
        }
        pendingLayout = null
        layoutSaved(pending.owner, ok)
    }

    property var customPinned: null
    property var starredApps: []
    property bool reorderMode: false
    // Rearranging ends by itself: a long press on a touch screen or over remote desktop can start it unnoticed.
    function touchReorder() { if (lamp.reorderMode) reorderIdle.restart() }
    property Timer reorderIdle: Timer { interval: DockConfig.reorderIdleMs; running: lamp.reorderMode; onTriggered: lamp.reorderMode = false }
    property int prefsWriteCount: 0
    property string queuedPrefsJson: ""

    property FileView prefsView: FileView {
        path: lamp.prefsFile
        watchChanges: false
        preload: true
        printErrors: false
        onLoaded: { lamp.parsePrefs(text()); lamp.prefsReady = true }
        onLoadFailed: lamp.prefsReady = true
    }

    function canonAppId(entryOrId) {
        if (!entryOrId) return ""
        if (typeof entryOrId === "string") return stripDesktop(entryOrId.trim())
        return stripDesktop(String(entryOrId.id || entryOrId.appId || entryOrId.startupClass || "").trim())
    }

    // The read-only runtime inventory derives bundled status from exact package/overlay provenance
    // and XDG OnlyShowIn/NotShowIn. The UI never promotes arbitrary category strings into system apps.
    property var desktopInventory: ({})
    property Process inventoryReader: Process {
        command: ["/usr/bin/python3", Quickshell.env("MIOS_DOCK_INVENTORY") || "/usr/libexec/mios/mios-dock-app-inventory"]
        stdout: StdioCollector {
            onStreamFinished: {
                try {
                    const data = JSON.parse(text)
                    if (data.schema_version === 1 && data.entries && typeof data.entries === "object") {
                        if (JSON.stringify(data.entries) !== JSON.stringify(lamp.desktopInventory)) lamp.desktopInventory = data.entries
                    }
                } catch(e) {}
            }
        }
    }
    function refreshInventory() { if (!inventoryReader.running) inventoryReader.running = true }
    property Timer inventoryTimer: Timer {
        interval: DockConfig.inventoryIntervalMs
        running: DockConfig.loaded
        repeat: true
        triggeredOnStart: true
        onTriggered: lamp.refreshInventory()
    }
    property Connections inventoryChanges: Connections {
        target: DesktopEntries.applications
        ignoreUnknownSignals: true
        function onValuesChanged() { lamp.refreshInventory() }
    }
    function desktopVisible(entry) {
        const meta = lamp.desktopInventory[lamp.canonAppId(entry).toLowerCase()]
        return !meta || meta.visible !== false
    }

    // Written by the root service mios-agent-apps.service. It is never an executable, URL or launch authority: an app
    // that opens (launch_admitted) comes in as an ordinary desktop entry, and only one that cannot shows as a preview.
    property var agentApps: []
    property FileView agentAppsView: FileView {
        path: Quickshell.env("MIOS_AGENT_APPS_CATALOG") || "/run/mios-agent-apps/catalog.json"
        watchChanges: true
        preload: true
        printErrors: false
        onLoaded: lamp.parseAgentApps(text())
        onFileChanged: reload()
        onLoadFailed: lamp.agentApps = []
    }
    function parseAgentApps(raw) {
        try {
            if (String(raw).length > 262144) throw "receipt too large"
            const value = JSON.parse(raw)
            if (value.schema_version !== 1 || !/^sha256:[0-9a-f]{64}$/.test(value.image_id || "")
                || !/^sha256:[0-9a-f]{64}$/.test(value.image_digest || "") || !Array.isArray(value.apps) || value.apps.length > 32) throw "invalid receipt"
            const rows = [], seen = new Set()
            for (const app of value.apps) {
                if (!app || !/^[a-z][a-z0-9-]{0,63}$/.test(app.id || "") || seen.has(app.id)
                    || app.desktop_id !== "mios-agent-apps." + app.id + ".desktop" || app.payload_present !== true) continue
                const aliases = Array.isArray(app.native_aliases) ? app.native_aliases.filter(id => typeof id === "string" && /^[A-Za-z0-9_.+@-]{1,200}\.desktop$/.test(id)) : []
                const name = String(app.title || app.id).slice(0,100)
                const icon = /^[a-zA-Z0-9_.+-]{1,100}$/.test(app.icon || "") ? app.icon : "application-x-executable-symbolic"
                rows.push({ id: app.desktop_id, agentId: app.id, name: name, icon: icon, aliases: aliases,
                    agentApp: true, agentAdmitted: app.launch_admitted === true, agentReason: String(app.reason || "Container launch not admitted").slice(0,180),
                    runtimeOnly: true, keywords: ["AI","container"] })
                seen.add(app.id)
            }
            lamp.agentApps = rows
        } catch(e) { lamp.agentApps = [] }
    }
    // Actual raster assets only from the bounded local verifier, never from a raw catalog URL.
    property var iconAssets: ({agent:{},services:{}})
    property Process iconReader: Process {
        command: ["/usr/bin/python3", Quickshell.env("MIOS_DOCK_ICON_ASSETS") || "/usr/libexec/mios/mios-dock-icon-assets"]
        stdout: StdioCollector {
            onStreamFinished: {
                try {
                    const v=JSON.parse(text)
                    if (v.schema_version!==1 || !v.agent || !v.services) return
                    if (JSON.stringify(v.agent)!==JSON.stringify(lamp.iconAssets.agent) || JSON.stringify(v.services)!==JSON.stringify(lamp.iconAssets.services))
                        lamp.iconAssets={agent:v.agent,services:v.services}
                } catch(e) {}
            }
        }
    }
    function refreshIcons() { if (!iconReader.running) iconReader.running=true }
    property Timer iconTimer: Timer {
        interval: 60000
        running: DockConfig.loaded
        repeat: true
        triggeredOnStart: true
        onTriggered: lamp.refreshIcons()
    }
    onAgentAppsChanged: refreshIcons()
    onServiceCatalogChanged: refreshIcons()
    function verifiedIcon(asset, folder, id) {
        if (!asset || typeof asset.url!=="string" || !/^[0-9a-f]{64}$/.test(asset.sha256 || "") || !/^[a-z][a-z0-9-]*$/.test(id)) return ""
        const expected="file://" + lamp.runtimeDir + "/" + folder + "/" + id + "-" + asset.sha256 + ".png"
        return asset.url===expected ? expected : ""
    }
    function iconSource(entry) {
        if (!entry) return ""
        if (entry.agentId) {
            const agent=lamp.iconAssets.agent[entry.agentId]
            const url=lamp.verifiedIcon(agent,"mios-agent-apps-icons",entry.agentId)
            if (url) return url
        }
        if (entry.meshServiceId) {
            const service=lamp.iconAssets.services[entry.meshServiceId]
            const url=lamp.verifiedIcon(service,"mios-dock-service-icons",entry.meshServiceId)
            if (url) return url
            if (service && /^[a-zA-Z0-9_.+-]{1,100}$/.test(service.theme || "")) return Quickshell.iconPath(service.theme,true)
        }
        const own = /^\/run\/mios-agent-apps\/icons\/[a-z][a-z0-9-]*\.png$/.exec(entry.icon || "")
        if (own) return "file://" + own[0]
        return Quickshell.iconPath(entry.icon || "application-x-executable-symbolic",true)
    }

    function mergeAgentApps(apps) {
        const rows = apps.slice()
        for (const sidecar of lamp.agentApps) {
            const aliases = new Set(sidecar.aliases.map(id => lamp.canonAppId(id).toLowerCase()))
            if (sidecar.agentAdmitted) {
                // One tile per app: a copy installed on the machine itself wins over the container's.
                const own = rows.findIndex(row => lamp.canonAppId(row) === lamp.canonAppId(sidecar))
                if (own >= 0 && rows.some(row => aliases.has(lamp.canonAppId(row).toLowerCase()))) rows.splice(own, 1)
                continue
            }
            const index = rows.findIndex(row => aliases.has(lamp.canonAppId(row).toLowerCase()))
            if (index < 0) rows.push(sidecar)
            else {
                const native = rows[index]
                // Keep exact native ID and actual native execution; no second fake tile or pin.
                rows[index] = { id: native.id, name: native.name, genericName: native.genericName, icon: native.icon,
                    keywords: native.keywords || [], agentApp: true, agentId: sidecar.agentId, agentAdmitted: false,
                    agentNative: native, agentReason: sidecar.agentReason }
            }
        }
        return rows
    }

    function catalogApplications(entries, pinned) {
        return lamp.meshApplications(AppLaunch.choices(entries, pinned), pinned).sort((a,b) => a.name.localeCompare(b.name))
    }
    function starredApplicationsFor(applications) {
        const out = []
        for (const id of lamp.starredApps || []) {
            const canonical = String(id).toLowerCase()
            const mesh = lamp.serviceCatalog.find(row => row.id.toLowerCase() === canonical)
            const app = mesh ? lamp.serviceEntry(mesh) : applications.find(a => lamp.canonAppId(a).toLowerCase() === canonical) || DesktopEntries.heuristicLookup(id)
            if (app && !app.noDisplay && !out.some(x => x.id === app.id)) out.push(app)
        }
        return out
    }

    // Virtual folders group only actual bundled entries, in the canonical category-policy order.
    function appGridRows(applications, starred, query, folderId) {
        const seen = new Set(), ordered = []
        for (const app of (starred || []).concat(applications || [])) {
            const id = lamp.canonAppId(app).toLowerCase()
            if (!id || seen.has(id) || !lamp.desktopVisible(app)) continue
            seen.add(id); ordered.push(app)
        }
        const entries = lamp.mergeAgentApps(ordered)
        const filter = String(query || "").trim().toLowerCase()
        if (filter) return entries.filter(e => [e.name, e.genericName, (e.keywords || []).join(" ")].join(" ").toLowerCase().includes(filter))
        if (!DockConfig.appFoldersEnabled) return entries
        const starredIds = new Set((starred || []).map(app => lamp.canonAppId(app).toLowerCase()))
        const groups = DockConfig.appFolderGroups.filter(g => g && /^[a-z0-9-]+$/.test(g.id || "") && g.name)
        const groupIds = new Set(), groupRows = []
        for (const group of groups) {
            if (groupIds.has(group.id)) continue
            groupIds.add(group.id)
            groupRows.push({ id: "mios-folder-" + group.id, folderId: group.id, name: String(group.name),
                icon: String(group.icon || DockConfig.folderIcon), folder: true, apps: [], mesh: group.mesh_services === true,
                categories: Array.isArray(group.categories) ? group.categories : [], roles: Array.isArray(group.package_roles) ? group.package_roles : [],
                fallback: group.fallback === true })
        }
        const mesh = groupRows.find(row => row.mesh), fallback = groupRows.find(row => row.fallback)
        const loose = []
        for (const app of entries) {
            const id = lamp.canonAppId(app).toLowerCase(), meta = lamp.desktopInventory[id]
            let group = mesh && /^mios-svc-[a-z0-9-]+$/.test(id) ? mesh : null
            if (!group && meta && meta.bundled === true && (!app.agentApp || app.agentNative)) {
                const cats = Array.isArray(meta.categories) ? meta.categories : []
                const roles = Array.isArray(meta.package_roles) ? meta.package_roles : []
                group = groupRows.find(row => row.categories.some(c => cats.includes(c)))
                    || groupRows.find(row => row.roles.some(r => roles.includes(r))) || fallback
            }
            if (!group || starredIds.has(id)) loose.push(app)
            else group.apps.push(app)
        }
        const opened = groupRows.find(row => row.folderId === folderId)
        if (opened && opened.apps.length) return [{ id: "mios-folder-back", folderBack: true,
            name: "Back · " + opened.name, icon: DockConfig.folderBackIcon }].concat(opened.apps)
        // Folders always first, then explicit stars and loose third-party/optional apps.
        return groupRows.filter(row => row.apps.length).concat(loose.filter(app => starredIds.has(lamp.canonAppId(app).toLowerCase())),
            loose.filter(app => !starredIds.has(lamp.canonAppId(app).toLowerCase())))
    }

    function folderSnapshot() {
        const apps = lamp.catalogApplications(DesktopEntries.applications.values, DockConfig.theme.dockPinned)
        const rows = lamp.appGridRows(apps, lamp.starredApplicationsFor(apps), "", "")
        return { enabled: DockConfig.appFoldersEnabled, rows: rows.map(row => ({ id: lamp.canonAppId(row), folder: !!row.folder,
            children: row.folder ? row.apps.map(app => lamp.canonAppId(app)) : [], agent_app: row.agentId || "" })) }
    }

    function parsePrefs(raw) {
        if (prefsWriter.running || lamp.queuedPrefsJson !== "") return
        try {
            const j = JSON.parse(String(raw || "").trim() || "{}")
            if (j && typeof j === "object") {
                lamp.userLayout = checkedLayout(j.layout)
                if (Array.isArray(j.pinned)) {
                    const p = []
                    for (const id of j.pinned) {
                        const c = canonAppId(id)
                        if (c && p.indexOf(c) < 0) p.push(c)
                    }
                    lamp.customPinned = p
                }
                if (j.sync && Number.isInteger(j.sync.revision) && j.sync.revision >= 0) {
                    lamp.pinsRevision = j.sync.revision
                    lamp.pinsUnsent = j.sync.unsent === true
                }
                if (Array.isArray(j.before_sync)) lamp.pinsBeforeSync = j.before_sync
                if (Array.isArray(j.starred)) {
                    const s = []
                    for (const id of j.starred) {
                        const c = canonAppId(id)
                        if (c && s.indexOf(c) < 0) s.push(c)
                    }
                    lamp.starredApps = s
                }
            }
        } catch (e) {
            /* keep current state on malformed JSON */
        }
    }

    function effectivePinned(defaultPinned) {
        if (Array.isArray(lamp.customPinned)) return lamp.customPinned
        const out = []
        const src = Array.isArray(defaultPinned) ? defaultPinned : []
        for (const id of src) {
            const c = canonAppId(id)
            if (c && out.indexOf(c) < 0) out.push(c)
        }
        return out
    }

    function isPinned(entryOrId, defaultPinned) {
        const c = canonAppId(entryOrId)
        if (!c) return false
        const list = effectivePinned(defaultPinned)
        return list.some(id => id.toLowerCase() === c.toLowerCase())
    }

    function isStarred(entryOrId) {
        const c = canonAppId(entryOrId)
        if (!c) return false
        return lamp.starredApps.some(id => id.toLowerCase() === c.toLowerCase())
    }

    function prefsPayload(change) {
        const pins = change ? change.pins : lamp.customPinned
        const layout = change ? change.layout : lamp.userLayout
        return JSON.stringify({
            version: 1,
            updated_ms: Date.now(),
            layout: layout || undefined,
            pinned: Array.isArray(pins) ? pins : undefined,
            starred: Array.isArray(lamp.starredApps) ? lamp.starredApps : [],
            sync: lamp.pinsRevision >= 0 ? { revision: lamp.pinsRevision, unsent: lamp.pinsUnsent || !!(change && change.reordered) } : undefined,
            before_sync: lamp.pinsBeforeSync || undefined
        })
    }
    function savePrefs() {
        const payload = prefsPayload(null)
        if (!prefsWriter.running && !pendingLayout) {
            prefsWriter.payload = payload
            prefsWriter.running = true
        } else {
            queuedPrefsJson = payload
        }
    }

    property Process prefsWriter: Process {
        property string payload: ""
        command: ["sh", "-c",
            "f=$1; j=$2; d=${f%/*}; [ -n \"$d\" ] || d=.; mkdir -p \"$d\" 2>/dev/null || true; " +
            "t=\"$d/.${f##*/}.tmp.$$\"; printf '%s\\n' \"$j\" > \"$t\" && mv -f \"$t\" \"$f\"",
            "sh", lamp.prefsFile, prefsWriter.payload]
        onExited: (code, status) => {
            if (code === 0) lamp.prefsWriteCount++
            const completing = !!lamp.pendingLayout
            if (completing) lamp.finishLayoutWrite(code === 0)
            if (lamp.queuedPrefsJson) {
                // A concurrent star edit must keep the layout that just reached disk.
                prefsWriter.payload = completing ? lamp.prefsPayload(null) : lamp.queuedPrefsJson
                lamp.queuedPrefsJson = ""
                prefsWriter.running = true
            }
        }
    }

    // ---- The same pins on every machine (mios_pipe/dock_pins.py) ----------------------------------------------------
    // The login database the machines share keeps one ordered list per person, with a version. This machine's MiOS
    // service asks it for the account the kernel says is asking: nothing here holds a name, a password or a token. The
    // file above keeps the last list, so the dock is the same without a network. An edit made offline is sent later, and
    // only when nobody changed the list meanwhile; otherwise the newer list from the database is shown.
    property bool prefsReady: false
    property int pinsRevision: -1               // the version the list here is based on; -1: never asked, 0: there was none
    property bool pinsUnsent: false             // the list here has an edit the database does not have yet
    property var pinsBeforeSync: null           // this machine's own list from before the first sync replaced it
    property var pinsRequest: null
    property int pinsSyncStatus: -1             // the last answer; 0: none
    property Timer pinsTimer: Timer {
        interval: Math.max(1000, DockConfig.pinsSyncMs)
        running: DockConfig.loaded && DockConfig.pinsSyncMs > 0 && lamp.prefsReady && DockConfig.serviceUrl !== ""
        repeat: true
        triggeredOnStart: true
        onTriggered: lamp.syncPins()
    }
    // Several quick moves go out as one change.
    property Timer pinsSoon: Timer { interval: 400; onTriggered: lamp.syncPins() }

    function changePins(list) {
        lamp.customPinned = list
        lamp.pinsUnsent = true
        savePrefs()
        if (pinsTimer.running) pinsSoon.restart()
    }

    function samePins(a, b) { return JSON.stringify(a) === JSON.stringify(b) }

    function takePins(answer) {
        if (!answer || !Number.isInteger(answer.revision)) return
        if (Array.isArray(answer.pins)) {
            if (lamp.pinsRevision < 0 && Array.isArray(lamp.customPinned) && !samePins(lamp.customPinned, answer.pins))
                lamp.pinsBeforeSync = lamp.customPinned
            if (!samePins(lamp.customPinned, answer.pins)) lamp.customPinned = answer.pins
            lamp.pinsUnsent = false
        } else {
            // The first machine with a list of its own shares it; an empty one says nothing about the other machines.
            lamp.pinsUnsent = Array.isArray(lamp.customPinned) && lamp.customPinned.length > 0
        }
        lamp.pinsRevision = answer.revision
        savePrefs()
        if (lamp.pinsUnsent) pinsSoon.restart()
    }

    function syncPins() {
        if (lamp.pendingLayout) return
        if (lamp.pinsRequest) {
            // An answer that never comes must not end the sync; the next tick asks again.
            if (Date.now() - lamp.pinsRequest.began < 10000) return
            const late = lamp.pinsRequest.xhr
            lamp.pinsRequest = null
            late.abort()
        }
        const url = DockConfig.serviceUrl
        if (!url || !lamp.prefsReady) return
        const sent = lamp.pinsRevision >= 0 && lamp.pinsUnsent && Array.isArray(lamp.customPinned) ? lamp.customPinned.slice() : null
        const xhr = new XMLHttpRequest()
        const mine = { xhr: xhr, began: Date.now() }
        lamp.pinsRequest = mine
        xhr.onreadystatechange = function () {
            if (xhr.readyState !== XMLHttpRequest.DONE || lamp.pinsRequest !== mine) return
            lamp.pinsRequest = null
            lamp.pinsSyncStatus = xhr.status
            let answer = null
            try { answer = JSON.parse(xhr.responseText) } catch (e) { return }
            if (sent && xhr.status === 200) {
                lamp.pinsRevision = answer.revision
                lamp.pinsUnsent = !samePins(lamp.customPinned, sent)        // changed again while it was sent
                savePrefs()
                if (lamp.pinsUnsent) pinsSoon.restart()
            } else if (sent ? xhr.status === 409 : xhr.status === 200 && !(lamp.pinsRevision >= 0 && lamp.pinsUnsent)
                       && answer.revision !== lamp.pinsRevision) {
                takePins(answer)
            }
        }
        xhr.open(sent ? "PUT" : "GET", url + "/portal/dock-pins")
        xhr.setRequestHeader("Accept", "application/json")
        if (sent) xhr.setRequestHeader("Content-Type", "application/json")
        xhr.send(sent ? JSON.stringify({ revision: lamp.pinsRevision, pins: sent }) : undefined)
    }

    // The account-gated mesh service catalog shares the pins' native loopback
    // identity gate. It is one singleton poll for all outputs, never a launch.
    property var serviceCatalog: []
    property bool catalogReady: false
    property var catalogRequest: null
    property Timer catalogTimer: Timer {
        interval: Math.max(1000, DockConfig.pinsSyncMs)
        running: DockConfig.loaded && DockConfig.pinsSyncMs > 0 && DockConfig.serviceUrl !== ""
        triggeredOnStart: true
        repeat: true
        onTriggered: lamp.refreshCatalog()
    }
    function catalogUnknown() {
        // On an interrupted poll, a remembered service is not still online.
        const next = lamp.serviceCatalog.map(s => Object.assign({}, s, { state: "unknown", href: "" }))
        if (JSON.stringify(next) !== JSON.stringify(lamp.serviceCatalog)) lamp.serviceCatalog = next
    }
    function refreshCatalog() {
        if (lamp.catalogRequest) {
            if (Date.now() - lamp.catalogRequest.began < 10000) return
            const late = lamp.catalogRequest.xhr
            lamp.catalogRequest = null
            late.abort()
            lamp.catalogUnknown()
        }
        if (!DockConfig.serviceUrl) return
        const xhr = new XMLHttpRequest()
        const mine = { xhr: xhr, began: Date.now() }
        lamp.catalogRequest = mine
        xhr.onreadystatechange = function () {
            if (xhr.readyState !== XMLHttpRequest.DONE || lamp.catalogRequest !== mine) return
            lamp.catalogRequest = null
            if (xhr.status === 403 || xhr.status === 401 || xhr.status === 404) {
                lamp.serviceCatalog = []
                lamp.catalogReady = false
                return
            }
            if (xhr.status !== 200) { lamp.catalogUnknown(); return }
            try {
                const answer = JSON.parse(xhr.responseText)
                if (!Array.isArray(answer.services)) { lamp.catalogUnknown(); return }
                const rows = [], seen = new Set()
                for (const s of answer.services) {
                    if (!s || !/^mios-svc-[a-z0-9-]+$/.test(s.id || "") || seen.has(s.id)) continue
                    const state = ["online", "offline", "unknown"].includes(s.state) ? s.state : "unknown"
                    const href = state === "online" && lamp.serviceHrefValid(s.href, s.service) ? s.href : ""
                    rows.push({ id: s.id, service: String(s.service || ""), name: String(s.name || s.id),
                        icon: String(s.icon || "applications-internet"), state: href ? "online" : (state === "online" ? "unknown" : state),
                        href: href, local_port: Number(s.local_port) || 0 })
                    seen.add(s.id)
                }
                // No model churn on identical polls. A revoked service is absent
                // from the fresh authorized response, even if once pinned.
                if (JSON.stringify(rows) !== JSON.stringify(lamp.serviceCatalog)) lamp.serviceCatalog = rows
                lamp.catalogReady = true
            } catch (e) { lamp.catalogUnknown() }
        }
        xhr.open("GET", DockConfig.serviceUrl + "/portal/dock-catalog")
        xhr.setRequestHeader("Accept", "application/json")
        xhr.send()
    }
    function serviceHrefValid(value, service) {
        // Never accept a URI from a process command, file, or arbitrary host.
        return typeof value === "string" && typeof service === "string" && /^[a-z0-9-]+$/.test(service)
            && value.startsWith("https://" + service + ".") && /^https:\/\/[a-z0-9-]+(?:\.[a-z0-9-]+)+\.ts\.net\/[^\s?#\\]*$/i.test(value)
    }
    function serviceEntry(row) {
        return { id: row.id + ".desktop", name: row.name, genericName: "Cluster service",
            icon: row.icon, keywords: [row.service, "cluster", "service"], noDisplay: false,
            meshService: true, meshServiceId: row.service, meshState: row.state, startupClass: "", appId: "" }
    }
    function meshApplications(local, pinned) {
        const available = []
        const known = new Set(lamp.serviceCatalog.map(s => s.id.toLowerCase()))
        for (const e of local) if (!known.has(lamp.canonAppId(e).toLowerCase())) available.push(e)
        for (const row of lamp.serviceCatalog) {
            if (row.state === "online" || lamp.isPinned(row.id, pinned))
                available.push(lamp.serviceEntry(row))
        }
        return available
    }
    function openService(entry) {
        if (!entry || !entry.meshService) return false
        const current = lamp.serviceCatalog.find(row => row.id === lamp.canonAppId(entry))
        // A stale entry held by a menu cannot launch when the account loses
        // entitlement or the service no longer answers.
        if (!current || current.state !== "online" || !lamp.serviceHrefValid(current.href, current.service)) return false
        return Qt.openUrlExternally(current.href)
    }

    function pinApp(entryOrId, defaultPinned) {
        const c = canonAppId(entryOrId)
        if (!c) return false
        const list = effectivePinned(defaultPinned).slice()
        if (!list.some(id => id.toLowerCase() === c.toLowerCase())) {
            list.push(c)
            changePins(list)
            return true
        }
        return false
    }

    function unpinApp(entryOrId, defaultPinned) {
        lamp.touchReorder()
        const c = canonAppId(entryOrId)
        if (!c) return false
        const list = effectivePinned(defaultPinned).filter(id => id.toLowerCase() !== c.toLowerCase())
        changePins(list)
        return true
    }

    function togglePin(entryOrId, defaultPinned) {
        if (isPinned(entryOrId, defaultPinned)) {
            unpinApp(entryOrId, defaultPinned)
            return false
        }
        pinApp(entryOrId, defaultPinned)
        return true
    }

    function movePin(entryOrId, delta, defaultPinned) {
        lamp.touchReorder()
        const c = canonAppId(entryOrId)
        if (!c || !delta) return false
        const list = effectivePinned(defaultPinned).slice()
        const idx = list.findIndex(id => id.toLowerCase() === c.toLowerCase())
        if (idx < 0) return false
        const target = Math.max(0, Math.min(list.length - 1, idx + delta))
        if (target === idx) return false
        const item = list.splice(idx, 1)[0]
        list.splice(target, 0, item)
        changePins(list)
        return true
    }

    function reorderPinTo(fromIndex, toIndex, defaultPinned) {
        const list = effectivePinned(defaultPinned).slice()
        if (fromIndex < 0 || fromIndex >= list.length || toIndex < 0 || toIndex >= list.length || fromIndex === toIndex) return false
        const item = list.splice(fromIndex, 1)[0]
        list.splice(toIndex, 0, item)
        changePins(list)
        return true
    }

    function starApp(entryOrId) {
        const c = canonAppId(entryOrId)
        if (!c) return false
        const list = (lamp.starredApps || []).slice()
        if (!list.some(id => id.toLowerCase() === c.toLowerCase())) {
            list.push(c)
            lamp.starredApps = list
            savePrefs()
            return true
        }
        return false
    }

    function unstarApp(entryOrId) {
        const c = canonAppId(entryOrId)
        if (!c) return false
        const list = (lamp.starredApps || []).filter(id => id.toLowerCase() !== c.toLowerCase())
        lamp.starredApps = list
        savePrefs()
        return true
    }

    function toggleStar(entryOrId) {
        if (isStarred(entryOrId)) {
            unstarApp(entryOrId)
            return false
        }
        starApp(entryOrId)
        return true
    }

    function moveStar(entryOrId, delta) {
        const c = canonAppId(entryOrId)
        if (!c || !delta) return false
        const list = (lamp.starredApps || []).slice()
        const idx = list.findIndex(id => id.toLowerCase() === c.toLowerCase())
        if (idx < 0) return false
        const target = Math.max(0, Math.min(list.length - 1, idx + delta))
        if (target === idx) return false
        const item = list.splice(idx, 1)[0]
        list.splice(target, 0, item)
        lamp.starredApps = list
        savePrefs()
        return true
    }

    function reorderStarTo(fromIndex, toIndex) {
        const list = (lamp.starredApps || []).slice()
        if (fromIndex < 0 || fromIndex >= list.length || toIndex < 0 || toIndex >= list.length || fromIndex === toIndex) return false
        const item = list.splice(fromIndex, 1)[0]
        list.splice(toIndex, 0, item)
        lamp.starredApps = list
        savePrefs()
        return true
    }

    function closeWindow(address) {
        const a = normAddress(address)
        if (!a) return "error: invalid address"
        const expr = "hl.dsp.window.close({window = \"address:" + a + "\"})"
        lastDispatched = expr
        Quickshell.execDetached(["hyprctl", "dispatch", expr])
        refreshSoon()
        return expr
    }

    function toggleShaderGlass(address) {
        const a = normAddress(address)
        if (a) {
            Quickshell.execDetached(["/usr/bin/mios-shaderglass", "native", "--window", a])
            return "native:" + a
        }
        return ""
    }

    // Per-output state reported by each Sidebar.qml instance: { "<output>": { visible, edge, output_rect, dock_rect, edge_rect, minimized_slot, icons, minimized } }
    property var outputs: ({})
    // Pending launches younger than 10 s: [{ id, time_ms, app_id, desktop_id, classes, output, rect }]
    property var pendingLaunches: []
    // Recently restored windows retained for 800ms so followDock never clobbers restore target
    property var restoringWindows: ({})
    property int writeCount: 0
    property int launchWriteCount: 0
    property int launchSeq: 0
    property string lastDispatched: ""

    function pruneRestoring() {
        const now = Date.now()
        let changed = false
        const next = Object.assign({}, restoringWindows)
        for (const k in next) {
            if (next[k] && typeof next[k].time_ms === "number" && now - next[k].time_ms >= 800) {
                delete next[k]
                changed = true
            }
        }
        if (changed) {
            restoringWindows = next
            refreshSoon()
        }
    }

    property Timer pruneRestoringTimer: Timer {
        interval: 100
        repeat: true
        running: Object.keys(lamp.restoringWindows).length > 0
        onTriggered: lamp.pruneRestoring()
    }

    // Optional fixture clients for window-less tests (MIOS_DOCK_FIXTURE_JSON).
    property var fixtureClients: []
    property FileView fixtureView: FileView {
        path: Quickshell.env("MIOS_DOCK_FIXTURE_JSON") || ""
        watchChanges: path !== ""
        preload: path !== ""
        printErrors: false
        onFileChanged: reload()
        onLoaded: lamp.parseFixture(text())
        onLoadFailed: lamp.fixtureClients = []
    }
    function parseFixture(t) {
        try {
            const j = JSON.parse(t) || ({})
            lamp.fixtureClients = Array.isArray(j.clients) ? j.clients : []
        } catch (e) {
            lamp.fixtureClients = []
        }
    }

    // ---- address & class helpers -----------------------------------------------------------------------------------
    function validAddr(a) {
        if (a === undefined || a === null) return false
        const s = String(a)
        if (!s || s !== s.trim()) return false
        const full = s.startsWith("0x") ? s : "0x" + s
        return /^0x[0-9a-fA-F]+$/.test(full) && !/[\r\n]/.test(full)
    }
    function normAddress(a) {
        if (!a) return ""
        const s = String(a).trim()
        if (!s) return ""
        const full = s.startsWith("0x") ? s : "0x" + s
        return (/^0x[0-9a-fA-F]+$/.test(full) && !/[\r\n]/.test(full)) ? full.toLowerCase() : ""
    }
    function addressOf(tl) {
        if (!tl) return ""
        if (tl.lastIpcObject && tl.lastIpcObject.address) return normAddress(tl.lastIpcObject.address)
        if (tl.address) return normAddress(tl.address)
        return ""
    }
    function windowInfo(address) {
        const a = normAddress(address)
        if (!a) return null
        for (const tl of Hyprland.toplevels.values) {
            if (addressOf(tl) === a) return tl.lastIpcObject || null
        }
        for (const c of lamp.fixtureClients) if (normAddress(c.address) === a) return c
        return null
    }
    function stripDesktop(id) {
        const s = String(id || "")
        return s.endsWith(".desktop") ? s.slice(0, -8) : s
    }
    function classesForEntry(entry, extraClasses) {
        const out = []
        function add(v) {
            if (!v || typeof v !== "string") return
            const s = v.trim()
            if (!s) return
            if (out.indexOf(s) < 0) out.push(s)
            const lo = s.toLowerCase()
            if (out.indexOf(lo) < 0) out.push(lo)
        }
        if (entry) {
            const base = stripDesktop(entry.id || entry.appId || "")
            add(base)
            add(entry.appId || "")
            add(entry.startupClass || "")
            add(entry.icon || "")
            const dot = base.lastIndexOf(".")
            if (dot >= 0 && dot + 1 < base.length) add(base.slice(dot + 1))
        }
        if (Array.isArray(extraClasses)) {
            for (const c of extraClasses) add(c)
        }
        return out
    }

    // ---- minimized windows (special:minimized) ---------------------------------------------------------------------
    // Origin output of a minimized window, authoritative: Hyprland keeps ONE monitor per workspace, so every window on
    // special:minimized reports the monitor of whichever window was minimized last (or re-homed after an unplug); the
    // lamp plugin records each window's own origin and publishes it to minimizedFile (plugin:mios_lamp:minimized_file,
    // rewritten only when the list changes). Read through inotify: no process per Hyprland event. The QML caches
    // below only cover a plugin that is not loaded, and they are lost when the shell restarts.
    property var pluginOrigin: ({})
    function parseLampStatus(t) {
        try {
            const j = JSON.parse(t)
            const m = {}
            if (j && Array.isArray(j.minimized)) {
                for (const e of j.minimized) {
                    const a = normAddress(e && e.address)
                    if (a && e.monitor) m[a] = String(e.monitor)
                }
            }
            lamp.pluginOrigin = m
        } catch (e) {
            // no plugin / not JSON: keep the caches as the only source
            lamp.pluginOrigin = ({})
        }
    }
    property FileView minimizedView: FileView {
        path: lamp.minimizedFile
        watchChanges: true
        printErrors: false
        onFileChanged: reload()
        onLoaded: lamp.parseLampStatus(text())
        onLoadFailed: lamp.pluginOrigin = ({})
    }
    property var originOutput: ({})
    property var originMonitorId: ({})
    function isLiveMonitorName(name) {
        if (!name) return false
        if (lamp.fixtureView.path !== "") return true
        const mons = Hyprland.monitors ? Hyprland.monitors.values : []
        if (!mons || mons.length === 0) return true
        for (let j = 0; j < mons.length; j++) {
            const m = mons[j]
            if (m && String(m.name) === name) return true
        }
        return false
    }
    function monitorIdForName(name) {
        if (!name) return -1
        const mons = Hyprland.monitors ? Hyprland.monitors.values : []
        for (let j = 0; j < mons.length; j++) {
            const m = mons[j]
            if (m && String(m.name) === name) return m.id
        }
        return -1
    }
    function monitorNameForId(monId) {
        if (monId === undefined || monId === null || monId < 0) return ""
        const mons = Hyprland.monitors ? Hyprland.monitors.values : []
        for (let j = 0; j < mons.length; j++) {
            const m = mons[j]
            if (m && m.id === monId && m.name) return String(m.name)
        }
        return ""
    }
    readonly property var minimizedWindows: {
        const res = []
        const seen = {}
        const targetWs = lamp.minimizedWorkspace
        for (const c of lamp.fixtureClients) {
            if (!c || c.mapped === false) continue
            const wsName = c.workspace && typeof c.workspace.name === "string" ? c.workspace.name : String(c.workspace || "")
            if (!wsName.startsWith("special:")) {
                const addr = normAddress(c.address)
                const monName = String(c.monitorName || c.monitor || "")
                if (addr && monName) lamp.originOutput[addr] = monName
            }
            if (wsName !== targetWs) continue
            const addr = normAddress(c.address)
            if (!addr || seen[addr]) continue
            seen[addr] = true
            const plugMon = lamp.pluginOrigin[addr] || ""
            res.push({
                address: addr,
                appId: String(c.class || c.initialClass || c.appId || ""),
                initialClass: String(c.initialClass || c.class || ""),
                title: String(c.title || c.class || addr),
                monitor: c.monitor !== undefined ? c.monitor : "",
                monitorName: plugMon || String(c.monitorName || c.monitor || "")
            })
        }
        if (lamp.fixtureView.path !== "") {
            for (const k in lamp.restoringWindows) {
                const rw = lamp.restoringWindows[k]
                if (rw && !seen[rw.address]) {
                    seen[rw.address] = true
                    res.push({
                        address: rw.address,
                        appId: rw.appId || "",
                        initialClass: rw.initialClass || rw.appId || "",
                        title: rw.title || rw.address,
                        monitor: rw.monitor !== undefined ? rw.monitor : "",
                        monitorName: rw.monitorName || ""
                    })
                }
            }
            return res
        }
        const tls = Hyprland.toplevels ? Hyprland.toplevels.values : []
        for (let i = 0; i < tls.length; i++) {
            const tl = tls[i]
            const o = tl ? tl.lastIpcObject : null
            const wsName = (o && o.workspace && o.workspace.name) ? String(o.workspace.name)
                         : (tl && tl.workspace && tl.workspace.name ? String(tl.workspace.name) : "")
            const tlWsName = (tl && tl.workspace && tl.workspace.name) ? String(tl.workspace.name) : ""
            const isSpecial = wsName.startsWith("special:") || tlWsName.startsWith("special:")
            const oMonId = (o && o.monitor !== undefined) ? o.monitor : -1
            const monNameFromO = monitorNameForId(oMonId)
            if (!isSpecial) {
                const addr = addressOf(tl)
                const monName = (o && o.monitorName ? String(o.monitorName) : "")
                              || monNameFromO
                              || (tl.monitor && tl.monitor.name ? String(tl.monitor.name) : "")
                if (addr && monName) lamp.originOutput[addr] = monName
                if (addr && oMonId >= 0) lamp.originMonitorId[addr] = oMonId
            }
            if (!isSpecial) continue
            if (wsName !== targetWs && tlWsName !== targetWs) continue
            if (o && o.mapped === false) continue
            const addr = addressOf(tl)
            if (!addr || seen[addr]) continue
            seen[addr] = true
            const cls = (o && o.class) ? String(o.class) : (tl.wayland ? String(tl.wayland.appId || "") : "")
            const initCls = (o && o.initialClass) ? String(o.initialClass) : cls
            const title = (o && o.title) ? String(o.title) : String(tl.title || cls || addr)
            const savedOrig = lamp.originOutput[addr] || ""
            const validOrig = isLiveMonitorName(savedOrig) ? savedOrig : ""
            const savedMonId = lamp.originMonitorId[addr] !== undefined ? lamp.originMonitorId[addr] : -1
            const validSavedMonName = monitorNameForId(savedMonId)
            const plugMon = lamp.pluginOrigin[addr] || ""
            const validPlug = isLiveMonitorName(plugMon) ? plugMon : ""
            const plugMonId = validPlug ? monitorIdForName(validPlug) : -1
            const effMonId = plugMonId >= 0 ? plugMonId : (validSavedMonName ? savedMonId : oMonId)
            const monName = validPlug
                          || validOrig
                          || monNameFromO
                          || validSavedMonName
            res.push({
                address: addr,
                appId: cls,
                initialClass: initCls,
                title: title,
                monitor: effMonId,
                monitorName: monName
            })
        }
        for (const k in lamp.restoringWindows) {
            const rw = lamp.restoringWindows[k]
            if (rw && !seen[rw.address]) {
                seen[rw.address] = true
                res.push({
                    address: rw.address,
                    appId: rw.appId || "",
                    initialClass: rw.initialClass || rw.appId || "",
                    title: rw.title || rw.address,
                    monitor: rw.monitor !== undefined ? rw.monitor : -1,
                    monitorName: rw.monitorName || ""
                })
            }
        }
        return res
    }

    function isMinimizedAddress(addr) {
        const a = normAddress(addr)
        if (!a) return false
        for (const m of minimizedWindows) if (m.address === a) return true
        return false
    }

    function isSpecialAddress(addr) {
        const a = normAddress(addr)
        if (!a) return false
        if (isMinimizedAddress(a)) return true
        const tls = Hyprland.toplevels ? Hyprland.toplevels.values : []
        for (let i = 0; i < tls.length; i++) {
            const tl = tls[i]
            if (addressOf(tl) !== a) continue
            const o = tl ? tl.lastIpcObject : null
            const wsName = (o && o.workspace && o.workspace.name) ? String(o.workspace.name)
                         : (tl && tl.workspace && tl.workspace.name ? String(tl.workspace.name) : "")
            if (wsName.startsWith("special:")) return true
        }
        return false
    }

    function minimizedForOutput(outputName, monitorId, isPrimary) {
        const out = []
        for (const m of minimizedWindows) {
            const savedOrig = lamp.originOutput[m.address] || ""
            const orig = (savedOrig && isLiveMonitorName(savedOrig)) ? savedOrig : (isLiveMonitorName(m.monitorName) ? m.monitorName : "")
            if (!outputName) {
                out.push(m)
            } else if (orig === outputName) {
                out.push(m)
            } else if (!orig && (m.monitorName === outputName || (monitorId !== undefined && monitorId >= 0 && m.monitor === monitorId))) {
                out.push(m)
            } else if (!orig && isPrimary) {
                out.push(m)
            }
        }
        return out
    }

    // ---- feature-detected dispatchers (contract (c)) ---------------------------------------------------------------
    function minimizeExpr(address) {
        const a = normAddress(address)
        const ws = lamp.minimizedWorkspace
        if (a) {
            return "(hl.plugin.mios_lamp and hl.plugin.mios_lamp.minimize({window = \"address:" + a + "\"}) or " +
                   "hl.dsp.window.move({workspace = \"" + ws + "\", window = \"address:" + a + "\", follow = false}))"
        }
        return "(hl.plugin.mios_lamp and hl.plugin.mios_lamp.minimize() or " +
               "hl.dsp.window.move({workspace = \"" + ws + "\", follow = false}))"
    }

    function restoreExpr(address, source) {
        const a = normAddress(address)
        const src = (source === "icon" || source === "minimized") ? source : ""
        const srcArg = src ? (", source = \"" + src + "\"") : ""
        if (a) {
            return "(hl.plugin.mios_lamp and hl.plugin.mios_lamp.restore({window = \"address:" + a + "\"" + srcArg + "}) or " +
                   "hl.dsp.window.move({workspace = \"e+0\", window = \"address:" + a + "\"}))"
        }
        return "(hl.plugin.mios_lamp and hl.plugin.mios_lamp.restore(" + (src ? "{source = \"" + src + "\"}" : "") +
               ") or hl.dsp.window.move({workspace = \"e+0\"}))"
    }

    function minimize(address) {
        if (address !== undefined && address !== null && String(address) !== "") {
            if (!validAddr(address)) return "error: invalid address"
        }
        const expr = minimizeExpr(address)
        lastDispatched = expr
        Quickshell.execDetached(["hyprctl", "dispatch", expr])
        refreshSoon()
        refreshAfterLamp.restart()
        return expr
    }

    function recordRestore(address, source, targetRect) {
        const a = normAddress(address)
        if (!a) return
        pruneRestoring()
        let meta = null
        for (const m of minimizedWindows) {
            if (m.address === a) { meta = m; break }
        }
        // A reversal before the minimize finishes has no tile to preserve.
        // A synthetic tile would widen the dock and move the icon mid-flight.
        if (!meta) return
        const next = Object.assign({}, restoringWindows)
        next[a] = {
            address: a,
            appId: meta.appId,
            initialClass: meta.initialClass,
            title: meta.title,
            monitor: meta.monitor,
            monitorName: meta.monitorName,
            rect: (Array.isArray(targetRect) && targetRect.length === 4) ? targetRect : [0, 0, 48, 48],
            source: (source === "icon" || source === "minimized") ? source : "minimized",
            time_ms: Date.now()
        }
        restoringWindows = next
    }

    function restore(address, source, targetRect) {
        if (address !== undefined && address !== null && String(address) !== "") {
            if (!validAddr(address)) return "error: invalid address"
        }
        const a = normAddress(address)
        const src = (source === "icon" || source === "minimized") ? source : ""
        recordRestore(a, src, targetRect)
        const expr = restoreExpr(a, src)
        lastDispatched = expr
        Quickshell.execDetached(["hyprctl", "dispatch", expr])
        refreshSoon()
        refreshAfterLamp.restart()
        return expr
    }

    // Collect a stored or running window into the workspace the operator is using now.
    function bringHere(address, source, targetRect) {
        if (!validAddr(address)) return "error: invalid address"
        const a = normAddress(address)
        recordRestore(a, source, targetRect)
        const commands = "dispatch hl.dsp.window.move({workspace = \"e+0\", window = \"address:" + a + "\", follow = false}); " +
                         "dispatch hl.dsp.focus({window = \"address:" + a + "\"})"
        lastDispatched = commands
        Quickshell.execDetached(["hyprctl", "--batch", commands])
        refreshSoon()
        refreshAfterLamp.restart()
        return commands
    }

    function rectForAddress(address, outputName) {
        const a = normAddress(address)
        if (!a) return [0, 0, 48, 48]
        const outs = lamp.outputs
        if (outputName && outs[outputName]) {
            const mins = outs[outputName].minimized || []
            for (let i = 0; i < mins.length; i++) {
                if (mins[i] && mins[i].address === a) return mins[i].rect
            }
            return outs[outputName].minimized_slot || outs[outputName].dock_rect || [0, 0, 48, 48]
        }
        for (const name in outs) {
            const mins = outs[name].minimized || []
            for (let i = 0; i < mins.length; i++) {
                if (mins[i] && mins[i].address === a) return mins[i].rect
            }
        }
        return [0, 0, 48, 48]
    }

    // ---- pure geometry calculator for an output's dock (used by Sidebar.qml and unit tests) ------------------------
    // params: { monX, monY, screenW, screenH, ui, edgeMargin, dockHeight, dockRevealPx, visible, edge,
    //           tiles: [{ kind: "drawer"|"icon"|"minimized", app_id, desktop_id, classes, address, scale }] }
    // Produce the tile positions once. The scene, hit targets and published lamp
    // rectangles all consume these same offsets, including variable-width widgets.
    function arrangeTiles(bands, apps, minimized, keyboard, provision, usual, gap, available, ranks) {
        const parts = {drawer:["drawer"],keyboard:keyboard ? ["keyboard"] : [],
            provision:provision > 0 ? ["provision"] : [],pins:[],running:[],minimized:[]}
        for (let i = 0; i < apps.length; ++i) parts[apps[i] ? "pins" : "running"].push("app" + i)
        for (let i = 0; i < minimized; ++i) parts.minimized.push("min" + i)
        if (ranks) parts.pins.sort((a, b) => ranks[a] - ranks[b])
        const keys = [], at = {}
        let slot = 0
        for (const band of bands) for (const section of band) {
            keys.push(...parts[section])
            if (section === "minimized") slot = keys.length
        }
        const count = keys.length - (provision > 0 ? 1 : 0)
        const separators = Math.max(0, keys.length - 1)
        const room = Math.max(1, available)
        const scale = Math.min(1, room / Math.max(1, count * usual + provision + separators * gap))
        const width = Math.max(1, Math.floor(usual * scale))
        const spacing = Math.max(0, Math.floor(gap * scale))
        const widgetWidth = Math.max(0, Math.floor(provision * scale))
        let x = 0
        for (const key of keys) {
            at[key] = x
            x += (key === "provision" ? widgetWidth : width) + spacing
        }
        return {order:keys, parts:parts, x:at, width:width, gap:spacing, widget:widgetWidth,
                row:Math.max(0, x - spacing), next:slot < keys.length ? at[keys[slot]] : x}
    }

    function computeOutputGeometry(p) {
        const ui = (p && p.ui > 0) ? Number(p.ui) : 1
        const monX = (p && isFinite(p.monX)) ? Number(p.monX) : 0
        const monY = (p && isFinite(p.monY)) ? Number(p.monY) : 0
        const screenLogicalW = (p && p.screenLogicalW > 0) ? Number(p.screenLogicalW) : 1920
        const screenLogicalH = (p && p.screenLogicalH > 0) ? Number(p.screenLogicalH) : 1080
        const edgeMargin = (p && p.edgeMargin > 0) ? Number(p.edgeMargin) : 8
        const dockHeight = (p && p.dockHeight > 0) ? Number(p.dockHeight) : 56
        const revealPx = (p && p.dockRevealPx > 0) ? Number(p.dockRevealPx) : 2
        const visible = !(p && p.visible === false)
        const edge = (p && typeof p.edge === "string" && p.edge) ? p.edge : "bottom"
        const list = (p && Array.isArray(p.tiles)) ? p.tiles : []

        let tileBaseW = dockHeight - edgeMargin
        let tileBaseH = dockHeight
        let spacing = edgeMargin
        const n = Math.max(1, list.length)
        let rowShellW = n * tileBaseW + Math.max(0, n - 1) * spacing
        const maxShellW = (screenLogicalW / ui) - 2 * edgeMargin
        const measured = p && p.rowPlan
        if (measured) {
            tileBaseW = measured.width
            spacing = measured.gap
            rowShellW = measured.row
        } else if (rowShellW > maxShellW) {
            spacing = Math.max(2, Math.floor((maxShellW - n * tileBaseW) / Math.max(1, n - 1)))
            rowShellW = n * tileBaseW + Math.max(0, n - 1) * spacing
            if (rowShellW > maxShellW) {
                tileBaseW = Math.max(16, Math.floor((maxShellW - Math.max(0, n - 1) * spacing) / n))
                tileBaseH = Math.min(dockHeight, Math.round(tileBaseW * (dockHeight / (dockHeight - edgeMargin))))
                rowShellW = n * tileBaseW + Math.max(0, n - 1) * spacing
            }
        }
        const dockShellW = Math.min(maxShellW, rowShellW + 2 * edgeMargin)
        const dockW = Math.round(ui * dockShellW)
        const dockH = Math.round(ui * dockHeight)
        const marginBottom = Math.round(edgeMargin * ui)
        const dockLocalX = Math.round((screenLogicalW - dockW) / 2)
        const dockLocalY = Math.round(screenLogicalH - marginBottom - dockH)
        const dockGlobalX = monX + dockLocalX
        const dockGlobalY = monY + dockLocalY

        const edgeH = Math.max(1, Math.round(revealPx * ui))
        const edgeRect = [dockGlobalX, monY + screenLogicalH - edgeH, dockW, edgeH]
        const dockRect = [dockGlobalX, dockGlobalY, dockW, dockH]

        const rowOffsetShellX = Math.max(0, (dockShellW - rowShellW) / 2)
        const icons = []
        const minimized = []
        let phoneRect = null
        let cursorShellX = rowOffsetShellX

        for (let i = 0; i < list.length; i++) {
            const it = list[i] || ({})
            if (measured) cursorShellX = rowOffsetShellX + measured.x[measured.order[i]]
            const mag = (typeof it.scale === "number" && it.scale > 0) ? it.scale : 1
            const w = Math.round(tileBaseW * ui * mag)
            const h = Math.round(tileBaseH * ui * mag)
            const cx = dockGlobalX + (cursorShellX + tileBaseW / 2) * ui
            const cy = dockGlobalY + (tileBaseH / 2) * ui
            const rx = Math.round(cx - w / 2)
            const ry = Math.round(cy - h / 2)
            const rect = [rx, ry, w, h]
            if (it.kind === "phone") phoneRect = rect
            if (it.kind === "icon" && it.app_id) {
                icons.push({
                    app_id: String(it.app_id),
                    desktop_id: String(it.desktop_id || (it.app_id + ".desktop")),
                    classes: Array.isArray(it.classes) && it.classes.length ? it.classes : [String(it.app_id)],
                    rect: rect
                })
            } else if (it.kind === "minimized" && it.address) {
                minimized.push({
                    address: normAddress(it.address),
                    rect: rect
                })
            }
            cursorShellX += tileBaseW + spacing
        }

        // Use the end of the selected minimized section for the next window.
        if (measured) cursorShellX = rowOffsetShellX + measured.next
        const slotW = Math.round(tileBaseW * ui)
        const slotH = Math.round(tileBaseH * ui)
        const slotX = Math.min(monX + screenLogicalW - marginBottom - slotW,
                               Math.round(dockGlobalX + cursorShellX * ui))
        const slotY = dockGlobalY
        const minimizedSlot = phoneRect || [slotX, slotY, slotW, slotH]

        return ({
            visible: visible,
            edge: edge,
            output_rect: [monX, monY, screenLogicalW, screenLogicalH],
            dock_rect: dockRect,
            edge_rect: edgeRect,
            minimized_slot: minimizedSlot,
            phone_rect: phoneRect,
            icons: icons,
            minimized: minimized
        })
    }

    // ---- atomic writers (<= 30 writes/s for dock icons; immediate for launches) ------------------------------------
    property bool dockDirty: false
    property string queuedDockJson: ""
    property real lastDockWriteMs: 0

    function setOutput(outputName, stateObj) {
        if (!outputName || !stateObj) return
        const prev = outputs[outputName]
        const nextJson = JSON.stringify(stateObj)
        if (prev && JSON.stringify(prev) === nextJson) return
        const next = Object.assign({}, outputs)
        next[outputName] = stateObj
        outputs = next
        scheduleDockWrite()
    }

    function removeOutput(outputName) {
        if (!outputName || !outputs[outputName]) return
        const next = Object.assign({}, outputs)
        delete next[outputName]
        outputs = next
        // A reload destroys the old sidebar after its successor publishes. Only
        // a surviving shell may commit a removal to the shared geometry file.
        Qt.callLater(lamp.scheduleDockWrite)
    }

    function pruneStaleOutputs() {
        if (lamp.fixtureView.path !== "") return
        const mons = Hyprland.monitors ? Hyprland.monitors.values : []
        if (!mons || mons.length === 0) return
        let changed = false
        const next = Object.assign({}, outputs)
        for (const k in next) {
            if (!isLiveMonitorName(k)) {
                delete next[k]
                changed = true
            }
        }
        if (changed) {
            outputs = next
            scheduleDockWrite()
        }
    }

    function buildDockPayload() {
        const filtered = {}
        for (const k in lamp.outputs) {
            if (isLiveMonitorName(k)) filtered[k] = lamp.outputs[k]
        }
        return JSON.stringify({
            version: 1,
            updated_ms: Date.now(),
            outputs: filtered
        })
    }

    function scheduleDockWrite() {
        dockDirty = true
        const elapsed = Date.now() - lastDockWriteMs
        if (elapsed >= 34) {
            flushDockWrite()
        } else if (!throttleTimer.running) {
            throttleTimer.interval = Math.max(1, Math.min(34, Math.round(34 - elapsed)))
            throttleTimer.start()
        }
    }

    function flushDockWrite() {
        throttleTimer.stop()
        if (!dockDirty && !queuedDockJson) return
        dockDirty = false
        queuedDockJson = ""
        lastDockWriteMs = Date.now()
        dockWriter.setText(buildDockPayload() + "\n")
    }

    property Connections generation: Connections {
        target: Quickshell
        function onReloadCompleted() {
            // Reassert the new generation even when replacing an older writer.
            if (Object.keys(lamp.outputs).length) Qt.callLater(lamp.scheduleDockWrite)
        }
    }

    property Timer throttleTimer: Timer {
        interval: 34
        repeat: false
        onTriggered: lamp.flushDockWrite()
    }

    // In-process atomic writes (QSaveFile temp + rename): no `sh` per dock change. Never read back (preload off).
    property FileView dockWriter: FileView {
        path: lamp.dockFile
        preload: false
        atomicWrites: true
        printErrors: false
        onSaved: lamp.writeCount++
    }

    // ---- launch recording (contract (b): 10 s prune, atomic write before spawning) ---------------------------------
    property string queuedLaunchJson: ""

    function recordLaunch(entry, outputName, rect) {
        const now = Date.now()
        const kept = []
        for (const p of pendingLaunches) {
            if (p && typeof p.time_ms === "number" && now - p.time_ms < 10000) kept.push(p)
        }
        const rawId = entry ? String(entry.id || entry.appId || entry.name || "app") : "app"
        const appId = stripDesktop(rawId)
        const desktopId = rawId.endsWith(".desktop") ? rawId : rawId + ".desktop"
        const classes = classesForEntry(entry, [])
        // AppLaunch passes through Component.createObject and asynchronous
        // preflight. On Qt this can be a QVariantList even for a JS input.
        const box = rect && rect.length === 4 ? Array.from(rect) : []
        let r = box.length === 4 && box.every(n => typeof n === "number" && isFinite(n))
            && box[2] > 0 && box[3] > 0 ? box : null
        if (!r || (r[0] === 0 && r[1] === 0 && r[2] <= 48 && r[3] <= 48)) {
            r = null
            const out = (outputName && lamp.outputs) ? lamp.outputs[outputName] : null
            if (out && Array.isArray(out.icons)) {
                for (const ic of out.icons) {
                    if (ic.app_id === appId || ic.desktop_id === desktopId) {
                        r = ic.rect
                        break
                    }
                }
            }
            if (!r && out && Array.isArray(out.dock_rect) && out.dock_rect.length === 4) {
                r = out.dock_rect
            }
            // If still not found and lamp.outputs has entries, check other outputs
            if (!r && lamp.outputs) {
                for (const k in lamp.outputs) {
                    const otherOut = lamp.outputs[k]
                    if (otherOut && Array.isArray(otherOut.icons)) {
                        for (const ic of otherOut.icons) {
                            if (ic.app_id === appId || ic.desktop_id === desktopId) {
                                r = ic.rect
                                break
                            }
                        }
                    }
                    if (r) break
                    if (otherOut && Array.isArray(otherOut.dock_rect) && otherOut.dock_rect.length === 4) {
                        r = otherOut.dock_rect
                        break
                    }
                }
            }
        }
        if (!r) r = [0, 0, 48, 48]
        launchSeq++
        const item = {
            id: String(now) + "-" + String(launchSeq) + "-" + appId,
            time_ms: now,
            app_id: appId,
            desktop_id: desktopId,
            classes: classes.length ? classes : [appId],
            output: String(outputName || ""),
            rect: r
        }
        kept.push(item)
        pendingLaunches = kept
        launchWriter.setText(JSON.stringify({ version: 1, pending: kept }) + "\n")
        return item
    }

    // blockWrites: the pending launch is on disk before the caller spawns the app (contract (b)); one small file.
    property FileView launchWriter: FileView {
        path: lamp.launchFile
        preload: false
        atomicWrites: true
        blockWrites: true
        printErrors: false
        onSaved: lamp.launchWriteCount++
    }

    // ---- Hyprland event listeners to keep minimizedWindows & monitor positions fresh -------------------------------
    readonly property var watchEvents: [
        "openwindow", "closewindow", "movewindow", "movewindowv2", "workspace", "workspacev2",
        "activespecial", "activespecialv2", "minimized", "configreloaded", "focusedmonv2",
        "activewindowv2", "monitoradded", "monitoraddedv2", "monitorremoved", "monitorremovedv2"
    ]
    function refreshSoon() {
        if (!refreshFast.running) refreshFast.start()
        refreshSettled.restart()
    }
    property Timer refreshFast: Timer {
        interval: 16
        onTriggered: { Hyprland.refreshToplevels(); Hyprland.refreshMonitors(); lamp.pruneStaleOutputs() }
    }
    property Timer refreshSettled: Timer {
        interval: 250
        onTriggered: { Hyprland.refreshToplevels(); Hyprland.refreshMonitors(); lamp.pruneStaleOutputs() }
    }
    // A lamp minimize moves the window to special:minimized after duration_minimize_ms (~520 ms).
    property Timer refreshAfterLamp: Timer {
        interval: 600
        onTriggered: { Hyprland.refreshToplevels(); Hyprland.refreshMonitors(); lamp.pruneStaleOutputs() }
    }
    property Connections hyprWatch: Connections {
        target: Hyprland
        function onRawEvent(event) {
            if (lamp.watchEvents.indexOf(event.name) >= 0) lamp.refreshSoon()
        }
    }
    Component.onCompleted: {
        if (fixtureView.path !== "") parseFixture(fixtureView.text())
        if (prefsView.path !== "") parsePrefs(prefsView.text())
        refreshSoon()
    }

    // ---- IPC target "docklamp" for headless inspection and end-to-end verification ---------------------------------
    property IpcHandler ipc: IpcHandler {
        target: "docklamp"
        function state(): string {
            return JSON.stringify({
                version: 1,
                dock_file: lamp.dockFile,
                launch_file: lamp.launchFile,
                prefs_file: lamp.prefsFile,
                write_count: lamp.writeCount,
                launch_write_count: lamp.launchWriteCount,
                prefs_write_count: lamp.prefsWriteCount,
                last_dispatched: lamp.lastDispatched,
                minimized_windows: lamp.minimizedWindows,
                plugin_origin: lamp.pluginOrigin,
                restoring_windows: lamp.restoringWindows,
                custom_pinned: lamp.customPinned,
                pins_sync: { revision: lamp.pinsRevision, unsent: lamp.pinsUnsent, status: lamp.pinsSyncStatus, before: lamp.pinsBeforeSync },
                starred_apps: lamp.starredApps,
                mesh_catalog: { ready: lamp.catalogReady, rows: lamp.serviceCatalog.map(row => ({ id: row.id, state: row.state })) },
                app_folders: lamp.folderSnapshot(),
                agent_apps: lamp.agentApps.map(app => ({ id: app.agentId, payload_present: true, launch_admitted: app.agentAdmitted })),
                verified_icons: { agent: Object.keys(lamp.iconAssets.agent).filter(id => !!lamp.verifiedIcon(lamp.iconAssets.agent[id],"mios-agent-apps-icons",id)),
                    mesh: Object.keys(lamp.iconAssets.services).filter(id => !!lamp.verifiedIcon(lamp.iconAssets.services[id],"mios-dock-service-icons",id)),
                    sources: Object.keys(lamp.iconAssets.services).map(id => ({id:id,source:lamp.iconAssets.services[id].source})) },
                reorder_mode: lamp.reorderMode,
                outputs: lamp.outputs,
                pending: lamp.pendingLaunches
            })
        }
        function flush(): string {
            lamp.scheduleDockWrite()
            return state()
        }
        function minimize(address: string): string {
            return lamp.minimize(address)
        }
        function restore(address: string, source: string): string {
            return lamp.restore(address, source)
        }
        function pin(appId: string): string {
            lamp.pinApp(appId, lamp.customPinned || [])
            return state()
        }
        function unpin(appId: string): string {
            lamp.unpinApp(appId, lamp.customPinned || [])
            return state()
        }
        function togglePin(appId: string): string {
            lamp.togglePin(appId, lamp.customPinned || [])
            return state()
        }
        function movePin(appId: string, delta: int): string {
            lamp.movePin(appId, delta, lamp.customPinned || [])
            return state()
        }
        function star(appId: string): string {
            lamp.starApp(appId)
            return state()
        }
        function unstar(appId: string): string {
            lamp.unstarApp(appId)
            return state()
        }
        function toggleStar(appId: string): string {
            lamp.toggleStar(appId)
            return state()
        }
        function moveStar(appId: string, delta: int): string {
            lamp.moveStar(appId, delta)
            return state()
        }
        function setReorderMode(on: bool): string {
            lamp.reorderMode = on
            return state()
        }
        function launch(appId: string, output: string): string {
            const out = lamp.outputs[output] || ({})
            let rect = out.minimized_slot || [0, 0, 48, 48]
            if (Array.isArray(out.icons)) {
                for (const ic of out.icons) {
                    if (ic.app_id === appId || ic.desktop_id === appId || (Array.isArray(ic.classes) && ic.classes.indexOf(appId) >= 0)) {
                        rect = ic.rect
                        break
                    }
                }
            }
            const item = lamp.recordLaunch({ id: appId + ".desktop", appId: appId, startupClass: appId, icon: appId }, output, rect)
            return JSON.stringify(item)
        }
    }
}
