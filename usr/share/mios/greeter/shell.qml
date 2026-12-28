// AI-hint: MiOS glass greeter: a Quickshell greetd client (Quickshell.Services.Greetd) run fullscreen inside
// cage by usr/libexec/mios/mios-greeter-session, which falls back to tuigreet whenever this greeter fails to
// start, crashes, hangs before "ready", or the operator presses F10. Tab/Shift+Tab move
// focus, Enter signs in, Up/Down pick a user, Left/Right or F2 pick a session, F11 reboot, F12 power off
// (each asks for a second press), F4 toggles the keyboard, Esc cancels. Colours/font come from the shared theme bridge
// (/etc/mios/theme/theme.json via Theme.qml -> ../quickshell/Theme.qml); nothing here is a palette.
// Status protocol with the launcher (MIOS_GREETER_STATUS file): "ready" once the window is up,
// "launched" after greetd accepted start_session, "fallback" when the operator asks for text login.
// AI-related: usr/libexec/mios/mios-greeter-session, tools/native/mios-gen/src/greeter.rs,
//   usr/share/mios/mios.toml [desktop.greeter], tests/greeter/
import QtQuick
import QtQuick.Shapes
import Quickshell
import Quickshell.Io
import Quickshell.Services.Greetd

ShellRoot {
    id: shell

    function env(name, dflt) {
        const v = Quickshell.env(name)
        return (v === undefined || v === null || String(v).length === 0) ? dflt : String(v)
    }

    readonly property bool dryRun: env("MIOS_GREETER_DRY_RUN", "0") === "1"
    readonly property string statusPath: env("MIOS_GREETER_STATUS", "")
    readonly property string statePath: env("MIOS_GREETER_STATE", "/var/cache/mios-greeter/state.json")
    readonly property string wallpaper: env("MIOS_GREETER_WALLPAPER", "")
    readonly property var rebootCmd: env("MIOS_GREETER_REBOOT_CMD", "systemctl reboot").split(" ").filter(s => s.length)
    readonly property var poweroffCmd: env("MIOS_GREETER_POWEROFF_CMD", "systemctl poweroff").split(" ").filter(s => s.length)

    readonly property var theme: Glass.theme

    Users {
        id: users
        passwd: shell.env("MIOS_GREETER_PASSWD", "/etc/passwd")
        minUid: parseInt(shell.env("MIOS_GREETER_MIN_UID", "1000"), 10)
        maxUid: parseInt(shell.env("MIOS_GREETER_MAX_UID", "59999"), 10)
    }

    Sessions {
        id: sessions
        dirs: shell.env("MIOS_GREETER_SESSION_DIRS", "/usr/share/wayland-sessions:/usr/share/xsessions").split(":").filter(s => s.length)
        preferred: shell.env("MIOS_GREETER_DEFAULT_SESSION", "hyprland")
        onListChanged: login.syncSession()
    }

    // ---- launcher status + remembered choice -------------------------------------------------
    FileView {
        id: statusFile
        path: shell.statusPath
        preload: false
        blockWrites: true
        atomicWrites: true
        printErrors: false
    }
    property string statusWord: ""
    property bool heartbeatTick: false
    function writeStatus(s) {
        statusWord = s
        // FileView skips identical writes. Alternate the trailing newline so
        // the launcher sees a fresh mtime while the first line stays stable.
        heartbeatTick = s === "ready" && !heartbeatTick
        if (shell.statusPath.length > 0) statusFile.setText(s + (heartbeatTick ? "\n\n" : "\n"))
    }
    // A QML Timer shares the animation tick, which can pause on an idle
    // output. Use the shell's wall clock so the event loop itself proves life.
    SystemClock {
        id: wallClock
        precision: SystemClock.Seconds
        onDateChanged: {
            if (shell.statusWord === "ready" && seconds % 5 === 0)
                shell.writeStatus("ready")
        }
    }

    FileView {
        id: stateFile
        path: shell.statePath
        preload: true
        blockWrites: true
        atomicWrites: true
        printErrors: false
        onLoaded: {
            try {
                const st = JSON.parse(text())
                if (st.user && login.username.length === 0) login.setUser(st.user)
                if (st.session && shell.env("MIOS_GREETER_BOOT_SESSION", "").length === 0) {
                    login.rememberedSession = st.session; login.syncSession()
                }
            } catch (e) { /* first boot or unreadable: defaults stand */ }
        }
    }
    // Carry the operator's last tuigreet user over on the first glass boot.
    FileView {
        path: shell.env("MIOS_GREETER_TUIGREET_CACHE", "/var/cache/tuigreet") + "/lastuser"
        preload: true
        printErrors: false
        onLoaded: if (login.username.length === 0) login.setUser(text().trim())
    }

    Process { id: power }

    // ---- greetd conversation -----------------------------------------------------------------
    QtObject {
        id: login
        property string username: ""
        property int sessionIndex: 0
        property string rememberedSession: ""
        property string phase: "credentials"     // credentials | prompt | launching
        property bool busy: false
        property string message: ""
        property bool messageIsError: false
        property string promptText: ""
        property bool promptEcho: false
        property string pendingSecret: ""
        property bool secretSent: false
        property string confirm: ""              // "" | reboot | poweroff

        readonly property var session: sessions.list.length > 0
            ? sessions.list[Math.max(0, Math.min(sessionIndex, sessions.list.length - 1))] : null

        function setUser(name) {
            if (!name || name.length === 0) return
            username = name
            if (ui.userField) ui.userField.text = name
            if (ui.passwordField) ui.passwordField.forceActiveFocus()
        }
        function syncSession() {
            const want = rememberedSession.length > 0 ? rememberedSession : sessions.preferred
            const i = sessions.indexOfId(want)
            sessionIndex = i >= 0 ? i : 0
        }
        function cycleSession(step) {
            const n = sessions.list.length
            if (n > 0) sessionIndex = (sessionIndex + step + n) % n
        }
        function cycleUser(step) {
            const n = users.list.length
            if (n === 0) return
            let i = users.indexOfName(ui.userField.text)
            i = i < 0 ? 0 : (i + step + n) % n
            ui.userField.text = users.list[i].name
        }
        function say(text, isError) { message = text; messageIsError = isError }
        function reset(keepMessage) {
            busy = false
            phase = "credentials"
            pendingSecret = ""
            secretSent = false
            promptText = ""
            ui.promptField.text = ""
            ui.passwordField.text = ""
            if (!keepMessage) message = ""
        }

        function submit() {
            if (busy) return
            confirm = ""
            if (phase === "prompt") {
                busy = true
                Greetd.respond(ui.promptField.text)
                ui.promptField.text = ""
                return
            }
            const user = ui.userField.text.trim()
            if (user.length === 0) { say("Enter a user name.", true); ui.userField.forceActiveFocus(); return }
            if (!session) { say("No login sessions found in " + sessions.dirs.join(", ") + ". Press F10 for text login.", true); return }
            if (!Greetd.available) { say("greetd is not reachable (GREETD_SOCK). Press F10 for text login.", true); return }
            username = user
            pendingSecret = ui.passwordField.text
            ui.passwordField.text = ""
            secretSent = false
            busy = true
            say("Signing in…", false)
            Greetd.createSession(user)
        }

        function cancel() {
            confirm = ""
            if (Greetd.state !== GreetdState.Inactive) Greetd.cancelSession()
            reset(false)
            ui.passwordField.text = ""
            ui.passwordField.forceActiveFocus()
        }

        function launchEnv() {
            const s = session
            const desk = s.desktopNames.split(";").filter(x => x.length)
            const out = ["XDG_SESSION_TYPE=" + s.type, "XDG_SESSION_DESKTOP=" + s.id]
            if (desk.length > 0) out.push("XDG_CURRENT_DESKTOP=" + desk.join(":"))
            return out
        }

        function textLogin() {
            if (Greetd.state !== GreetdState.Inactive) Greetd.cancelSession()
            shell.writeStatus("fallback")
            Qt.quit()
        }

        function powerAction(kind) {
            if (confirm !== kind) {
                confirm = kind
                say(kind === "reboot" ? "Press F11 again (or Enter on Reboot) to restart. Esc cancels."
                                      : "Press F12 again (or Enter on Power off) to shut down. Esc cancels.", false)
                return
            }
            confirm = ""
            const cmd = kind === "reboot" ? shell.rebootCmd : shell.poweroffCmd
            // Test mode never powers the host off with the default commands; tests pass stub commands.
            const explicit = shell.env(kind === "reboot" ? "MIOS_GREETER_REBOOT_CMD" : "MIOS_GREETER_POWEROFF_CMD", "").length > 0
            if (shell.dryRun && !explicit) { say("Test mode: would run " + cmd.join(" "), false); return }
            say(kind === "reboot" ? "Restarting…" : "Shutting down…", false)
            power.command = cmd
            power.startDetached()
        }
    }

    Connections {
        target: Greetd
        function onAuthMessage(message, error, responseRequired, echoResponse) {
            if (!responseRequired) {
                // PAM info/error text (e.g. "account expires soon"); Quickshell answers it for us.
                login.say(message, error)
                return
            }
            if (!echoResponse && !login.secretSent) {
                login.secretSent = true
                const s = login.pendingSecret
                login.pendingSecret = ""
                Greetd.respond(s)
                return
            }
            // A further PAM question (one-time code, password change, ...): ask the operator.
            login.busy = false
            login.phase = "prompt"
            login.promptText = message
            login.promptEcho = echoResponse
            ui.promptField.text = ""
            login.say("", false)
            ui.promptField.forceActiveFocus()
        }
        function onAuthFailure(message) {
            login.reset(true)
            const raw = message ? String(message) : ""
            const plain = raw.length === 0 || /AUTH_ERR|authentication failure|USER_UNKNOWN/i.test(raw)
            login.say(plain ? "Wrong password or unknown user \u201c" + login.username + "\u201d. Try again, or F10 for text login."
                            : "Sign-in failed for " + login.username + ": " + raw, true)
            ui.passwordField.text = ""
            ui.passwordField.forceActiveFocus()
        }
        function onReadyToLaunch() {
            login.pendingSecret = ""
            login.phase = "launching"
            login.say("Starting " + login.session.name + "…", false)
            Greetd.launch(login.session.argv, login.launchEnv(), false)
        }
        function onLaunched() {
            stateFile.setText(JSON.stringify({ user: login.username, session: login.session.id }) + "\n")
            shell.writeStatus("launched")
            Qt.quit()
        }
        function onError(error) {
            login.reset(true)
            login.say("greetd error: " + error, true)
            ui.passwordField.forceActiveFocus()
        }
    }

    // Without a greetd socket this greeter cannot log anyone in: hand over to tuigreet.
    Timer {
        interval: 4000
        running: !Greetd.available && !shell.dryRun
        onTriggered: login.textLogin()
    }

    // ---- surface -----------------------------------------------------------------------------
    FloatingWindow {
        id: ui
        title: "MiOS Greeter"
        color: shell.theme.bg
        implicitWidth: 1280
        implicitHeight: 800

        // Qt window dimensions already include output scaling. Fit the whole
        // login UI once, including touch targets, on a logical 720p canvas.
        readonly property real loginScale: Math.max(1, Math.min(width / 1280, height / 720))
        property alias userField: userField
        property alias passwordField: passwordField
        property alias promptField: promptField

        Component.onCompleted: readyTimer.start()
        Timer {
            id: readyTimer
            interval: 250
            onTriggered: {
                shell.writeStatus("ready")
                if (login.username.length > 0) passwordField.forceActiveFocus()
                else userField.forceActiveFocus()
                root.requestControllerGridFocus()
            }
        }

        // Backdrop: theme gradient, optional wallpaper, soft glow behind the card.
        Rectangle {
            anchors.fill: parent
            gradient: Gradient {
                GradientStop { position: 0.0; color: shell.theme.bg }
                GradientStop { position: 0.6; color: Qt.darker(shell.theme.bg, 1.35) }
                GradientStop { position: 1.0; color: Qt.darker(shell.theme.accent, 1.6) }
            }
        }
        Image {
            anchors.fill: parent
            visible: status === Image.Ready
            source: shell.wallpaper.length > 0 ? "file://" + shell.wallpaper : ""
            fillMode: Image.PreserveAspectCrop
            asynchronous: true
        }

        FocusScope {
            id: root
            width: ui.width / ui.loginScale
            height: ui.height / ui.loginScale
            scale: ui.loginScale
            transformOrigin: Item.TopLeft
            focus: true

            property var lastField: userField
            readonly property var targetField: login.phase === "prompt" ? promptField
                : lastField === passwordField ? passwordField : userField
            // Explicitly leaving the grid remains possible. Otherwise a
            // controller-only user gets the desktop-style keyboard highlight
            // immediately when the local input field becomes the target.
            property bool suppressControllerGridFocus: false
            function requestControllerGridFocus() {
                if (shell.statusWord !== "ready" || suppressControllerGridFocus
                        || !keyboard.controllerFocusMode || login.busy)
                    return
                Qt.callLater(() => {
                    const field = root.targetField
                    if (shell.statusWord === "ready" && !root.suppressControllerGridFocus
                            && keyboard.controllerFocusMode && !login.busy
                            && field && field.visible && field.enabled && !keyboard.activeFocus
                            && field.activeFocus)
                        keyboard.enterFocus(false)
                })
            }
            function followFocus(item) {
                lastField = item
                Qt.callLater(scroll.reveal)
                requestControllerGridFocus()
            }

            Keys.onPressed: event => {
                switch (event.key) {
                case Qt.Key_F2: login.cycleSession(event.modifiers & Qt.ShiftModifier ? -1 : 1); event.accepted = true; break
                case Qt.Key_F3: login.cycleUser(1); userField.forceActiveFocus(); event.accepted = true; break
                case Qt.Key_F4: keyboard.toggle(); event.accepted = true; break
                case Qt.Key_F10: login.textLogin(); event.accepted = true; break
                case Qt.Key_F11: login.powerAction("reboot"); event.accepted = true; break
                case Qt.Key_F12: login.powerAction("poweroff"); event.accepted = true; break
                case Qt.Key_Escape: login.cancel(); event.accepted = true; break
                }
            }

            // Clock
            Column {
                visible: y + implicitHeight + card.gapPx <= card.y
                anchors.horizontalCenter: parent.horizontalCenter
                anchors.top: parent.top
                anchors.topMargin: parent.height * 0.08
                spacing: Glass.hairline * 2
                Text {
                    id: clockText
                    anchors.horizontalCenter: parent.horizontalCenter
                    color: theme.fg
                    font.family: theme.fontFamily
                    font.pixelSize: theme.fontSize * 6
                    font.weight: Font.Light
                    text: Qt.formatTime(wallClock.date, "HH:mm")
                }
                Text {
                    anchors.horizontalCenter: parent.horizontalCenter
                    color: theme.subtle
                    font.family: theme.fontFamily
                    font.pixelSize: theme.fontSize + 4
                    text: Qt.formatDate(wallClock.date, "dddd d MMMM yyyy")
                }
            }

            // Soft radial accent glow behind the card (cage has no compositor blur to frost against).
            Shape {
                id: glow
                width: card.width * 1.8; height: card.height * 1.8
                anchors.centerIn: card
                preferredRendererType: Shape.CurveRenderer
                ShapePath {
                    strokeWidth: -1
                    fillGradient: RadialGradient {
                        centerX: glow.width / 2; centerY: glow.height / 2
                        focalX: centerX; focalY: centerY
                        centerRadius: Math.max(glow.width, glow.height) / 2
                        GradientStop { position: 0.0; color: theme.withAlpha(theme.accent, 0.42) }
                        GradientStop { position: 0.55; color: theme.withAlpha(theme.accent, 0.14) }
                        GradientStop { position: 1.0; color: theme.withAlpha(theme.accent, 0.0) }
                    }
                    PathRectangle { x: 0; y: 0; width: glow.width; height: glow.height }
                }
            }

            // Glass card (unified SSOT shape/size/padding tokens + concentric specular highlight)
            GlassSurface {
                id: card
                readonly property real padPx: Glass.panelPad
                readonly property real gapPx: Glass.gap
                readonly property real available: loginDock.y - 2 * gapPx
                readonly property bool compact: available < theme.fontSize * 32 || root.width < 460
                readonly property real margin: compact ? gapPx : padPx * 2
                anchors.horizontalCenter: parent.horizontalCenter
                y: gapPx + (available - height) * (keyboard.expanded ? 0.5 : 0.6)
                width: Math.min(parent.width - gapPx * 2, 460)
                height: Math.max(1, Math.min(form.implicitHeight + margin * 2, available))
                color: theme.withAlpha(theme.bg, theme.scrimOpacity)
                specular: true

                Flickable {
                    id: scroll
                    anchors.fill: parent
                    anchors.margins: card.margin
                    clip: true
                    boundsBehavior: Flickable.StopAtBounds
                    contentWidth: width
                    contentHeight: form.implicitHeight
                    function reveal() {
                        const item = sessionRow.activeFocus ? sessionRow : loginButton.activeFocus ? loginButton : root.targetField
                        if (!item || !item.visible) return
                        const bottom = item.y + item.height
                        if (bottom > contentY + height) contentY = Math.min(item.y, bottom - height)
                        if (item.y < contentY) contentY = item.y
                        contentY = Math.max(0, Math.min(contentY, contentHeight - height))
                    }
                    onHeightChanged: Qt.callLater(reveal)
                    onContentHeightChanged: Qt.callLater(reveal)

                Column {
                    id: form
                    width: scroll.width
                    spacing: card.compact ? card.gapPx : card.gapPx * 2

                    Text {
                        visible: card.available > theme.fontSize * 22
                        text: "Sign in to MiOS"
                        color: theme.fg
                        font.family: theme.fontFamily
                        font.pixelSize: theme.titleFontSize + 6
                        font.bold: true
                    }

                    GlassField {
                        id: userField
                        onActiveFocusChanged: if (activeFocus) root.followFocus(userField)
                        theme: shell.theme
                        width: parent.width
                        label: "User"
                        placeholder: "user name"
                        hint: users.list.length > 1 ? "↑↓ / F3 switch" : ""
                        visible: login.phase !== "prompt"
                        enabled: !login.busy
                        KeyNavigation.tab: passwordField
                        KeyNavigation.backtab: poweroffButton
                        Keys.onUpPressed: login.cycleUser(-1)
                        Keys.onDownPressed: {
                            if (users.list.length > 1) login.cycleUser(1)
                            else passwordField.forceActiveFocus()
                        }
                        onAccepted: {
                            root.followFocus(passwordField)
                            passwordField.forceActiveFocus()
                        }
                    }

                    GlassField {
                        id: passwordField
                        onActiveFocusChanged: if (activeFocus) root.followFocus(passwordField)
                        theme: shell.theme
                        width: parent.width
                        label: "Password"
                        placeholder: "password"
                        secret: true
                        visible: login.phase !== "prompt"
                        enabled: !login.busy
                        KeyNavigation.tab: sessionRow
                        KeyNavigation.backtab: userField
                        Keys.onUpPressed: userField.forceActiveFocus()
                        Keys.onDownPressed: {
                            if (keyboard.expanded) keyboard.enterFocus(false)
                            else sessionRow.forceActiveFocus()
                        }
                        onAccepted: login.submit()
                    }

                    GlassField {
                        id: promptField
                        onActiveFocusChanged: if (activeFocus) root.followFocus(promptField)
                        theme: shell.theme
                        width: parent.width
                        label: login.promptText
                        secret: !login.promptEcho
                        visible: login.phase === "prompt"
                        enabled: !login.busy
                        KeyNavigation.tab: loginButton
                        Keys.onDownPressed: {
                            if (keyboard.expanded) keyboard.enterFocus(false)
                            else loginButton.forceActiveFocus()
                        }
                        onAccepted: login.submit()
                    }

                    // Session chooser: Left/Right (or F2) cycle, Enter signs in.
                    GlassSurface {
                        id: sessionRow
                        onActiveFocusChanged: if (activeFocus) Qt.callLater(scroll.reveal)
                        MouseArea {
                            anchors.fill: parent
                            enabled: !login.busy
                            onClicked: mouse => login.cycleSession(mouse.x < width / 2 ? -1 : 1)
                        }
                        width: parent.width
                        height: Math.round(theme.fontSize * 3.4)
                        activeFocusOnTab: true
                        color: theme.withAlpha(theme.bg, activeFocus ? theme.selectionOpacity : theme.panelOpacity)
                        hairline: true
                        borderColor: activeFocus ? theme.cursor : theme.outlineColor
                        visible: login.phase !== "prompt"
                        KeyNavigation.tab: loginButton
                        KeyNavigation.backtab: passwordField
                        Keys.onUpPressed: passwordField.forceActiveFocus()
                        Keys.onDownPressed: loginButton.forceActiveFocus()
                        Keys.onLeftPressed: login.cycleSession(-1)
                        Keys.onRightPressed: login.cycleSession(1)
                        Keys.onReturnPressed: login.submit()
                        Keys.onEnterPressed: login.submit()
                        Text {
                            anchors.left: parent.left; anchors.leftMargin: card.padPx
                            anchors.verticalCenter: parent.verticalCenter
                            text: "‹"
                            color: sessionRow.activeFocus ? theme.cursor : theme.muted
                            font.pixelSize: theme.fontSize + 10
                        }
                        Column {
                            anchors.centerIn: parent
                            Text {
                                anchors.horizontalCenter: parent.horizontalCenter
                                text: login.session ? login.session.name : "No sessions found"
                                color: login.session ? theme.fg : theme.error
                                font.family: theme.fontFamily
                                font.pixelSize: theme.fontSize + 3
                                font.bold: true
                            }
                            Text {
                                anchors.horizontalCenter: parent.horizontalCenter
                                text: "Session " + (sessions.list.length ? (login.sessionIndex + 1) + "/" + sessions.list.length : "") + "  ·  F2"
                                color: theme.muted
                                font.family: theme.fontFamily
                                font.pixelSize: theme.fontSize - 1
                            }
                        }
                        Text {
                            anchors.right: parent.right; anchors.rightMargin: card.padPx
                            anchors.verticalCenter: parent.verticalCenter
                            text: "›"
                            color: sessionRow.activeFocus ? theme.cursor : theme.muted
                            font.pixelSize: theme.fontSize + 10
                        }
                    }

                    GlassButton {
                        id: loginButton
                        onActiveFocusChanged: if (activeFocus) Qt.callLater(scroll.reveal)
                        theme: shell.theme
                        width: parent.width
                        primary: true
                        text: login.busy ? "Signing in…" : (login.phase === "prompt" ? "Continue" : "Sign in")
                        keyHint: "Enter"
                        KeyNavigation.tab: keyboard.expanded ? keyboard : keyboardButton
                        KeyNavigation.backtab: login.phase === "prompt" ? promptField : sessionRow
                        Keys.onUpPressed: (login.phase === "prompt" ? promptField : sessionRow).forceActiveFocus()
                        Keys.onDownPressed: {
                            if (keyboard.expanded) keyboard.enterFocus(false)
                            else keyboardButton.forceActiveFocus()
                        }
                        onActivated: login.submit()
                    }

                    Text {
                        id: messageText
                        width: parent.width
                        wrapMode: Text.Wrap
                        visible: text.length > 0
                        text: login.message
                        textFormat: Text.PlainText
                        color: login.messageIsError ? theme.error : theme.subtle
                        font.family: theme.fontFamily
                        font.pixelSize: theme.fontSize + 1
                        font.bold: login.messageIsError
                    }
                }
                }
            }

            // The latest MiOS dock composition: one shared glass material,
            // a stable bottom control row, and the same keyboard layout
            // revealed above that row. Cage has no authenticated desktop,
            // so only these local login actions are admitted to the dock.
            GlassSurface {
                id: loginDock
                readonly property real barHeight: shell.theme.dockHeight
                readonly property real keyboardHeight: keyboard.expanded
                    ? Math.min(root.height * 0.44, shell.theme.fontSize * 26) : 0
                width: keyboard.expanded
                    ? root.width - 2 * Glass.gap
                    : Math.min(root.width - 2 * Glass.gap, buttons.implicitWidth + 2 * Glass.inset)
                height: barHeight + keyboardHeight + 2 * Glass.inset
                anchors.horizontalCenter: parent.horizontalCenter
                anchors.bottom: parent.bottom
                anchors.bottomMargin: Glass.gap
                color: Glass.fill
                specular: true
                clip: true

                LoginKeyboard {
                    id: keyboard
                    theme: shell.theme
                    field: root.targetField
                    onFieldNavigation: key => {
                        if (login.phase === "prompt") promptField.forceActiveFocus()
                        else if (field === userField && (key === "Up" || key === "Down")) {
                            login.cycleUser(key === "Up" ? -1 : 1)
                            userField.forceActiveFocus()
                        } else if (field === passwordField) userField.forceActiveFocus()
                        else passwordField.forceActiveFocus()
                    }
                    devicesPath: shell.dryRun ? shell.env("MIOS_GREETER_TEST_DEVICES", "/proc/bus/input/devices")
                                              : "/proc/bus/input/devices"
                    nativeDeviceScan: !shell.dryRun
                    inputdCommand: shell.env("MIOS_GREETER_INPUTD", "/usr/libexec/mios/mios-inputd")
                    enabled: !login.busy
                    onControllerFocusModeChanged: {
                        if (controllerFocusMode) root.requestControllerGridFocus()
                        else if (physicalKeyboardPresent && activeFocus
                                 && field && field.visible && field.enabled)
                            field.forceActiveFocus()
                    }
                    width: loginDock.width - 2 * Glass.inset
                    height: loginDock.keyboardHeight
                    anchors.horizontalCenter: parent.horizontalCenter
                    anchors.bottom: buttons.top
                    KeyNavigation.tab: keyboardButton
                    KeyNavigation.backtab: loginButton
                    onExitFocus: dir => {
                        if (dir < 0) {
                            root.suppressControllerGridFocus = true
                            root.targetField.forceActiveFocus()
                            Qt.callLater(() => { root.suppressControllerGridFocus = false })
                        } else keyboardButton.forceActiveFocus()
                    }
                    onCancelRequested: login.cancel()
                }

                // Hints share the footer only when there is room for all controls.
                Row {
                    anchors.left: parent.left
                    anchors.leftMargin: card.padPx
                    anchors.verticalCenter: buttons.verticalCenter
                    visible: width + card.padPx * 2 < buttons.x
                    Text {
                        color: theme.subtle
                        font.family: theme.fontFamily
                        font.pixelSize: theme.fontSize
                        text: "Tab next  ·  F4 keys  ·  Esc cancel"
                            + (shell.dryRun ? "  ·  TEST MODE" : "")
                    }
                }
                Row {
                    id: buttons
                    anchors.horizontalCenter: parent.horizontalCenter
                    anchors.bottom: parent.bottom
                    anchors.bottomMargin: Glass.inset
                    height: loginDock.barHeight
                    spacing: Glass.gap
                    readonly property bool compact: root.width < theme.fontSize * 58
                    readonly property real cell: Math.max(1, (root.width - 2 * Glass.gap - 2 * Glass.inset - 3 * spacing) / 4)
                    GlassButton {
                        id: keyboardButton
                        theme: shell.theme
                        width: buttons.compact ? buttons.cell : implicitWidth
                        height: buttons.height
                        text: keyboard.expanded ? "Hide keys" : "Keyboard"
                        icon: "\u{f030c}"
                        iconActive: keyboard.expanded
                        Accessible.name: keyboard.expanded ? "Hide keyboard" : "Show keyboard"
                        keyHint: buttons.compact ? "" : "F4"
                        KeyNavigation.tab: textLoginButton
                        KeyNavigation.backtab: keyboard.expanded ? keyboard : loginButton
                        Keys.onUpPressed: {
                            if (keyboard.expanded) keyboard.enterFocus(true)
                            else loginButton.forceActiveFocus()
                        }
                        Keys.onDownPressed: if (keyboard.expanded) keyboard.enterFocus(false)
                        onActivated: keyboard.toggle()
                    }
                    GlassButton {
                        id: textLoginButton
                        Keys.onUpPressed: {
                            if (keyboard.expanded) keyboard.enterFocus(true)
                            else loginButton.forceActiveFocus()
                        }
                        Keys.onDownPressed: if (keyboard.expanded) keyboard.enterFocus(false)
                        width: buttons.compact ? buttons.cell : implicitWidth
                        height: buttons.height
                        theme: shell.theme
                        text: buttons.compact ? "Text" : "Text login"
                        keyHint: buttons.compact ? "" : "F10"
                        KeyNavigation.tab: rebootButton
                        KeyNavigation.backtab: keyboardButton
                        onActivated: login.textLogin()
                    }
                    GlassButton {
                        id: rebootButton
                        Keys.onUpPressed: {
                            if (keyboard.expanded) keyboard.enterFocus(true)
                            else loginButton.forceActiveFocus()
                        }
                        Keys.onDownPressed: if (keyboard.expanded) keyboard.enterFocus(false)
                        width: buttons.compact ? buttons.cell : implicitWidth
                        height: buttons.height
                        theme: shell.theme
                        text: login.confirm === "reboot" ? "Confirm reboot" : "Reboot"
                        keyHint: buttons.compact ? "" : "F11"
                        danger: login.confirm === "reboot"
                        KeyNavigation.tab: poweroffButton
                        KeyNavigation.backtab: textLoginButton
                        onActivated: login.powerAction("reboot")
                    }
                    GlassButton {
                        id: poweroffButton
                        Keys.onUpPressed: {
                            if (keyboard.expanded) keyboard.enterFocus(true)
                            else loginButton.forceActiveFocus()
                        }
                        Keys.onDownPressed: if (keyboard.expanded) keyboard.enterFocus(false)
                        width: buttons.compact ? buttons.cell : implicitWidth
                        height: buttons.height
                        theme: shell.theme
                        text: login.confirm === "poweroff" ? "Confirm power off" : "Power off"
                        keyHint: buttons.compact ? "" : "F12"
                        danger: login.confirm === "poweroff"
                        KeyNavigation.tab: login.phase === "prompt" ? promptField : userField
                        KeyNavigation.backtab: rebootButton
                        onActivated: login.powerAction("poweroff")
                    }
                }
            }
        }
    }
}
