#!/usr/bin/env python3
# AI-hint: What a person at a MiOS desktop has to find working: the system dconf defaults (font, cursor, window buttons)
#          reach GTK apps, the default cursor theme is the MiOS one, Steam's
#          pop-ups become MiOS notifications, the desktop target starts every service that belongs to it, the on-screen
#          keyboard types and the lock screen comes up. Each case runs the real install stage or program in private and reads the result the way an application does.
# AI-related: automation/10-locale-theme.sh, automation/57-gnome.sh, etc/dconf/db/local.d/00-mios-theme, usr/share/mios/mios.toml, usr/libexec/mios/mios-steam-notify-bridge, usr/share/mios/quickshell/VirtualKeyboard.qml, usr/share/mios/theme/templates/hyprlock.conf.tmpl
# AI-functions: Sandbox, SystemThemeDefaults, SessionEnvironment, SteamNotifications, SessionServices, OnScreenKeyboard, KeyboardKeys, LockScreen, LockingOnRequest, Launchers, AdministratorPrompt, Packages, ShellParts
import importlib.util
import json
import os
import pathlib
import re
import resource
import shutil
import shlex
import subprocess
import tempfile
import tomllib
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
SSOT = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))


class Sandbox(unittest.TestCase):
    """A private copy of the few writable trees a stage touches; everything else of the host is read-only."""

    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="mios-desktop-")
        self.addCleanup(self.temporary.cleanup)
        self.base = pathlib.Path(self.temporary.name)
        self.bin = self.base / "bin"
        self.bin.mkdir()

    def stub(self, *names: str) -> None:
        for name in names:
            (self.bin / name).symlink_to("/usr/bin/true")

    def run_in(self, argv: list[str], binds: dict[str, pathlib.Path], env: dict[str, str] | None = None):
        command = ["bwrap", "--unshare-user", "--uid", "0", "--gid", "0", "--ro-bind", "/", "/", "--dev", "/dev",
                   "--proc", "/proc", "--tmpfs", "/tmp", "--ro-bind", str(ROOT), "/tmp/tree",
                   "--ro-bind", str(self.bin), "/tmp/bin"]
        for target, source in binds.items():
            command += ["--bind", str(source), target]
        settings = {"PATH": "/tmp/bin:/usr/bin:/usr/sbin", "HOME": "/tmp", "XDG_RUNTIME_DIR": "/tmp", **(env or {})}
        for key, value in settings.items():
            command += ["--setenv", key, value]
        return subprocess.run(command + argv, capture_output=True, text=True, timeout=60)


@unittest.skipUnless(shutil.which("bwrap"), "bubblewrap is not installed")
class SystemThemeDefaults(Sandbox):
    @unittest.skipUnless(shutil.which("dconf") and os.path.isdir("/usr/share/dconf"), "dconf is not installed")
    def test_gtk_apps_read_the_system_defaults_after_the_theme_stage(self):
        etc, share = self.base / "etc-dconf", self.base / "share-dconf"
        shutil.copytree(ROOT / "etc/dconf", etc)
        (etc / "profile").mkdir(exist_ok=True)
        (etc / "profile/user").write_text("user-db:user\nsystem-db:local\n")
        share.mkdir()
        self.stub("flatpak", "glib-compile-schemas")
        binds = {"/etc/dconf": etc, "/usr/share/dconf": share}
        stage = self.run_in(["bash", "/tmp/tree/automation/10-locale-theme.sh"], binds)
        self.assertEqual(stage.returncode, 0, stage.stdout + stage.stderr)
        font = f"{SSOT['theme']['font']['family']} {SSOT['theme']['font']['size']}"
        wanted = {
            "/org/gnome/desktop/interface/font-name": font,
            "/org/gnome/desktop/interface/monospace-font-name": font,
            "/org/gnome/desktop/interface/gtk-theme": SSOT["appearance"]["gtk_theme"],
            "/org/gnome/desktop/interface/icon-theme": SSOT["appearance"]["icon_theme"],
            "/org/gnome/desktop/interface/cursor-theme": SSOT["theme"]["cursor_linux"]["theme"],
            "/org/gnome/desktop/wm/preferences/button-layout": SSOT["appearance"]["client_decoration_layout"],
        }
        for key, value in wanted.items():
            with self.subTest(key=key):
                read = self.run_in(["dconf", "read", key], binds, {"XDG_CONFIG_HOME": "/tmp/none"})
                self.assertEqual(read.stdout.strip(), f"'{value}'", read.stderr)

    def test_default_cursor_theme_is_the_mios_one(self):
        text = (ROOT / "automation/57-gnome.sh").read_text(encoding="utf-8")
        block = re.search(r'mios_ok "Bibata cursor installed[^\n]*\n(.*?)mkdir -p /usr/share/cursors', text, re.S)
        self.assertIsNotNone(block, "57-gnome.sh: no step after the cursor theme is installed")
        theme = SSOT["theme"]["cursor_linux"]["theme"]
        icons, alternatives = self.base / "icons", self.base / "alternatives"
        (icons / theme / "cursors").mkdir(parents=True)
        (icons / theme / "cursor.theme").write_text(f"[Icon Theme]\nName={theme}\n")
        (icons / "default").mkdir()
        (icons / "default/index.theme").write_text("[Icon Theme]\nInherits=Adwaita\n")  # as libXcursor ships it
        alternatives.mkdir()
        (self.bin / "step.sh").write_text("set -euo pipefail\nmios_ok() { :; }\n"
                                          f"BIBATA_DIR=/usr/share/icons/{theme}\n" + block.group(1))
        result = self.run_in(["bash", "/tmp/bin/step.sh"],
                             {"/usr/share/icons": icons, "/etc/alternatives": alternatives,
                              "/var/lib/alternatives": alternatives})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(f"Inherits={theme}\n", (icons / "default/index.theme").read_text())


class SessionEnvironment(unittest.TestCase):
    """What the session tells every application about the MiOS look has to exist, and has to last past the login."""

    def test_the_compositor_does_not_replace_the_cursor_setting(self):
        self.assertIs(SSOT["desktop"]["hyprland"]["config"]["cursor"].get("sync_gsettings_theme"), False)

    def test_nothing_replaces_the_look_of_modern_gnome_apps(self):
        """With GTK_THEME set, libadwaita leaves out its own style: no MiOS colours, small headings, old buttons."""
        files = [*(ROOT / "usr/lib/environment.d").glob("*.conf"), ROOT / "var/lib/flatpak/overrides/global",
                 ROOT / "automation/10-locale-theme.sh",
                 *(ROOT / "usr/libexec/mios" / name for name in ("mios-flatpak-init", "mios-gui-launch"))]
        setters = [str(p) for p in files if re.search(r"^(?!\s*#).*\bGTK_THEME=[\w\"$]", p.read_text(encoding="utf-8"), re.M)]
        self.assertEqual(setters, [])

    @unittest.skipUnless(shutil.which("qt6ct"), "qt6ct is not installed")
    def test_qt_apps_know_the_style_they_are_told_to_use(self):
        env = {}
        for path in sorted((ROOT / "usr/lib/environment.d").glob("*.conf")):
            env.update(re.findall(r"^(QT_\w+)=(.*)$", path.read_text(encoding="utf-8"), re.M))
        with tempfile.TemporaryDirectory(prefix="mios-qt-") as home:  # any widget program: this one stays until it is stopped
            result = subprocess.run(["timeout", "3", "qt6ct"], capture_output=True, text=True, timeout=20,
                                    env={**env, "PATH": "/usr/bin", "HOME": home, "XDG_RUNTIME_DIR": home, "LANG": "C.UTF-8",
                                         "QT_QPA_PLATFORM": "offscreen", "QT_FORCE_STDERR_LOGGING": "1"})
        self.assertEqual(result.returncode, 124, result.stderr)
        self.assertNotIn("invalid style override", result.stderr)


class SteamNotifications(unittest.TestCase):
    """The Steam bridge replaces Steam's own pop-up window with a MiOS notification, then closes that window."""

    def test_the_steam_popup_is_closed_with_a_dispatch_the_compositor_accepts(self):
        with tempfile.TemporaryDirectory(prefix="mios-steam-") as temporary:
            log = pathlib.Path(temporary, "log")
            for name in ("hyprctl", "notify-send"):
                program = pathlib.Path(temporary, name)
                program.write_text(f"""#!/bin/sh
{{ printf '%s\\0' {name} "$@"; printf '\\n'; }} >>"$STEAM_TEST_LOG"
echo '[]'
""")
                program.chmod(0o755)
            env = {**os.environ, "PATH": f"{temporary}:{os.environ['PATH']}", "STEAM_TEST_LOG": str(log)}
            for address, refused in (("55a8e1b20", False), ('1"})os.exit()', True)):
                event = f"openwindow>>{address},1,steam,notificationtoasts_48_desktop"
                done = subprocess.run([ROOT / "tools/lib/miosd.sh", "mios-steam-notify-bridge", "--test-event", event],
                                      env=env, capture_output=True, text=True, timeout=30)
                if done.returncode == 127:
                    self.skipTest(done.stderr.strip())
                self.assertEqual(done.returncode, 0, done.stderr)
                self.assertEqual("not a window address" in done.stderr, refused, done.stderr)
            sent = [line.split("\0")[:-1] for line in log.read_text().splitlines()]
        self.assertEqual([argv[2:] for argv in sent if argv[:2] == ["hyprctl", "dispatch"]],
                         [['hl.dsp.window.close({window = "address:0x55a8e1b20"})']])
        self.assertIn(["notify-send", "-a", "Steam"], [argv[:3] for argv in sent])


class SessionServices(unittest.TestCase):
    """No machine enables the desktop's user units one by one: mios-desktop.target pulls them all in."""

    def test_the_desktop_target_starts_every_unit_that_belongs_to_it(self):
        units = SSOT["user_units"]
        wanted = units["mios-desktop.target"]["Unit"]["Wants"].split()
        members = [name for name, unit in units.items()
                   if "mios-desktop.target" in str(unit.get("Install", {}).get("WantedBy", "")).split()]
        self.assertIn("mios-shell.service", members)
        self.assertEqual([name for name in members if name not in wanted], [])

    def test_the_shell_is_skipped_while_no_compositor_runs(self):
        """Exit codes 1 to 254 of ExecCondition skip the unit; anything else starts it or counts as a failure to retry."""
        condition = SSOT["user_units"]["mios-shell.service"]["Service"].get("ExecCondition", "/usr/bin/true").split()
        candidate = ROOT / condition[0].lstrip("/")
        if candidate.is_file():
            condition = ["/bin/sh", str(candidate), *condition[1:]]
        self.assertNotIn("hyprctl", condition[0], "ExecCondition must not block on hyprctl IPC")
        with tempfile.TemporaryDirectory(prefix="mios-no-session-") as runtime:
            ended = {"PATH": "/usr/bin", "XDG_RUNTIME_DIR": runtime, "WAYLAND_DISPLAY": "wayland-missing"}
            for env in (ended, {"PATH": "/usr/bin", "XDG_RUNTIME_DIR": runtime}):
                self.assertIn(subprocess.run(condition, env=env, capture_output=True, timeout=20).returncode, range(1, 255))

    def test_ibus_adopts_fedora_generic_service_without_duplicate_bus_name(self):
        units=SSOT["user_units"]
        unit=units["mios-ibus.service"]
        service=unit["Service"]
        upstream="org.freedesktop.IBus.session.generic.service"
        self.assertIn("mios-ibus.service",units["mios-desktop.target"]["Unit"]["Wants"].split())
        self.assertEqual(service["Type"],"exec")
        self.assertNotIn("BusName",service)
        self.assertFalse(any(u.get("Service",{}).get("BusName")=="org.freedesktop.IBus"
                             for name,u in units.items() if name.startswith("mios-")))
        self.assertEqual(unit["Unit"]["ConditionEnvironment"],"XDG_CURRENT_DESKTOP=Hyprland")
        self.assertEqual(unit["Unit"]["Requisite"],"graphical-session.target")
        self.assertNotIn("Wants",unit["Unit"])
        self.assertNotIn("Requires",unit["Unit"])
        self.assertEqual(service["ExecStart"],"/usr/bin/ibus-daemon --panel disable --xim")
        self.assertIn("gnome-session-initialized.target",service["ExecCondition"][0])
        self.assertIn("NameHasOwner",service["ExecCondition"][1])
        self.assertIn("GetConnectionUnixProcessID",service["ExecStartPost"][1])
        self.assertNotIn(upstream+".d/10-mios-xim.conf",units)
        rel="mios-ibus.service"
        data=(ROOT/"usr/lib/systemd/user"/rel).read_text()
        for forbidden in ("BusName=", "--replace", "--enable-wayland-im", "XMODIFIERS"):
            self.assertNotIn(forbidden,data)
        generator=shutil.which("mios-unit-gen")
        if generator:
            r=subprocess.run([generator,"--toml",str(ROOT/"usr/share/mios/mios.toml"),"--render",rel,"--user"],
                             capture_output=True,timeout=10,check=True)
            self.assertEqual(r.stdout,(ROOT/"usr/lib/systemd/user"/rel).read_bytes())

    def test_ibus_guard_only_starts_when_gnome_not_active(self):
        # Evaluate the actual parsed unit condition with a private fake systemctl.
        # systemd $$ escapes a literal $ for the shell; no live user manager called.
        condition=shlex.split(SSOT["user_units"]["mios-ibus.service"]["Service"]["ExecCondition"][0])
        self.assertEqual(condition[:2],["/usr/bin/bash","-c"])
        # A shell function is a pure fixture; no executable in an untrusted
        # temporary directory and no actual systemctl call.
        mock = 'mios_test_systemctl() { [[ "$MOCK_FAIL" == 0 ]] || return 1; printf "%s\\n" "$MOCK_STATE"; }\n'
        script=mock+condition[2].replace("$$","$").replace("/usr/bin/systemctl","mios_test_systemctl")
        for state in ("inactive","failed","active","activating","deactivating","unknown",""):
            with self.subTest(state=state):
                r=subprocess.run(["/usr/bin/bash","-c",script],env={"MOCK_STATE":state,"MOCK_FAIL":"0"},
                                 capture_output=True,timeout=2)
                self.assertEqual(r.returncode,0 if state in ("inactive","failed") else 1,r.stderr)
        r=subprocess.run(["/usr/bin/bash","-c",script],env={"MOCK_STATE":"inactive","MOCK_FAIL":"1"},
                         capture_output=True,timeout=2)
        self.assertNotEqual(r.returncode,0)

    @unittest.skipUnless(shutil.which("systemd-analyze") and
                         pathlib.Path("/usr/lib/systemd/user/org.freedesktop.IBus.session.generic.service").is_file() and
                         pathlib.Path("/usr/lib/systemd/user/org.freedesktop.IBus.session.GNOME.service").is_file(),
                         "Fedora upstream generic IBus unit or systemd-analyze missing")
    def test_ibus_duplicate_bus_name_reproduction_and_new_unit_verification(self):
        upstream=pathlib.Path("/usr/lib/systemd/user/org.freedesktop.IBus.session.generic.service")
        source=ROOT/"usr/lib/systemd/user"
        with tempfile.TemporaryDirectory(prefix="mios-ibus-unit-verify-") as home:
            root=pathlib.Path(home)
            def fixture(name,old,vendors):
                path=root/name;path.mkdir()
                shutil.copyfile(upstream,path/upstream.name)
                gnome=upstream.with_name("org.freedesktop.IBus.session.GNOME.service")
                shutil.copyfile(gnome,path/gnome.name)
                for t in ("basic.target","shutdown.target","graphical-session.target",
                          "gnome-session-initialized.target","gnome-session.target","mios-desktop.target"):
                    (path/t).write_text("[Unit]\nDescription=Private verification fixture\nDefaultDependencies=no\n")
                (path/"session.slice").write_text("[Unit]\nDescription=Private verification slice\nDefaultDependencies=no\n")
                (path/"dbus.socket").write_text("[Unit]\nDescription=Private verification socket\nDefaultDependencies=no\n[Socket]\nListenStream=%t/mios-private-verify-bus\nService=dbus.service\n")
                (path/"dbus.service").write_text("[Unit]\nDescription=Private D-Bus fixture\nDefaultDependencies=no\n[Service]\nType=oneshot\nExecStart=/usr/bin/true\n")
                unit=path/"mios-ibus.service"
                if old:
                    # Old defect: a second unit claims the exact upstream BusName.
                    unit.write_text("[Service]\nType=dbus\nBusName=org.freedesktop.IBus\nExecStart=/usr/bin/true\n")
                else:
                    shutil.copyfile(source/unit.name,unit)
                env={"PATH":"/usr/bin","HOME":home,"XDG_RUNTIME_DIR":home,"SYSTEMD_UNIT_PATH":str(path)}
                return subprocess.run(["systemd-analyze","--user","verify","--man=no","--generators=no",
                                       *[str(path/v) for v in vendors],str(unit)],env=env,
                                      capture_output=True,text=True,timeout=10)
            # Loaded GNOME blocks the generic vendor unit independently of MiOS.
            gnome="org.freedesktop.IBus.session.GNOME.service"
            old=fixture("old",True,[gnome]); vendor=fixture("vendor",False,[gnome,upstream.name])
            self.assertNotEqual(old.returncode,0)
            self.assertIn("same bus name org.freedesktop.IBus",old.stderr+old.stdout)
            self.assertNotEqual(vendor.returncode,0)
            self.assertIn("same bus name org.freedesktop.IBus",vendor.stderr+vendor.stdout)
            self.assertNotIn("mios-ibus.service: Two services",vendor.stderr+vendor.stdout)
            for name,loaded in (("gnome",[gnome]),("generic",[upstream.name])):
                valid=fixture(name,False,loaded)
                self.assertEqual(valid.returncode,0,valid.stderr+valid.stdout)

    @unittest.skipUnless(os.access("/usr/libexec/ibus-portal", os.X_OK) and shutil.which("dbus-run-session")
                         and shutil.which("gdbus") and shutil.which("ibus-daemon"),
                         "IBus or private D-Bus utilities missing")
    def test_the_ibus_portal_finds_a_daemon_in_the_session(self):
        # Run only the actual upstream generic daemon args under a disposable
        # session bus/home/runtime, never start or stop the host systemd unit.
        unit=SSOT["user_units"]["mios-ibus.service"]["Service"]
        daemon=shlex.join(shlex.split(unit["ExecStart"]))
        precheck=shlex.join([*shlex.split(unit["ExecCondition"][1])[:2],
                             shlex.split(unit["ExecCondition"][1])[2].replace("$$","$")])
        wait_ready=unit["ExecStartPost"][0]
        exact_pid=shlex.join([*shlex.split(unit["ExecStartPost"][1])[:2],
                              shlex.split(unit["ExecStartPost"][1])[2].replace("$$","$")])
        script=f"""set -eu
{precheck}
{daemon} &
daemon_pid=$!
trap 'kill "$daemon_pid" 2>/dev/null || true; wait "$daemon_pid" 2>/dev/null || true' EXIT
{wait_ready}
MAINPID="$daemon_pid" {exact_pid}
if MAINPID=1 {exact_pid}; then exit 1; fi
if {precheck}; then exit 1; fi
kill -0 "$daemon_pid"
# Wait for the actual private daemon before activating the separate portal;
# a racing activation can cache a failed startup while IBus is unavailable.
ready=0
for _ in $(seq 25); do
    if timeout --kill-after=1 1 ibus list-engine >/dev/null 2>&1; then
        ready=1
        break
    fi
    sleep 0.1
done
test "$ready" = 1
gdbus call --session --timeout 3 --dest org.freedesktop.portal.IBus --object-path /org/freedesktop/IBus --method org.freedesktop.IBus.Portal.CreateInputContext mios-ibus-test > "$HOME/context"
grep -q '/org/freedesktop/IBus/InputContext_' "$HOME/context"
"""
        with tempfile.TemporaryDirectory(prefix="mios-ibus-") as home:
            env={"PATH":"/usr/bin","HOME":home,"XDG_RUNTIME_DIR":home,"XDG_CONFIG_HOME":home+"/config",
                 "XDG_CACHE_HOME":home+"/cache","XDG_DATA_HOME":home+"/data",
                 "XDG_SESSION_TYPE":"wayland","GSETTINGS_BACKEND":"memory","NO_AT_BRIDGE":"1"}
            # A daemon/portal descendant must not hold the parent's capture
            # pipe after the bounded private session exits.
            with tempfile.TemporaryFile() as log:
                result=subprocess.run(["timeout","--kill-after=2","20","dbus-run-session","--","bash","-c",script],
                                      env=env,stdout=log,stderr=subprocess.STDOUT,timeout=25)
                log.seek(0);diagnostic=log.read().decode(errors="replace")
        self.assertEqual(result.returncode,0,diagnostic)


@unittest.skipUnless(shutil.which("node"), "node is not installed")
class OnScreenKeyboard(unittest.TestCase):
    """The on-screen keyboard types into other applications; the shell's own functions run here under node."""

    def functions(self, *names: str) -> str:
        qs = ROOT / "usr/share/mios/quickshell"
        text = "\n".join((qs / name).read_text(encoding="utf-8") for name in ("VirtualKeyboard.qml", "KeyboardLayout.qml"))
        out = []
        for name in names:
            found = re.search(rf"^    function {name}\(.*?^    \}}$", text, re.S | re.M)
            out.append(found.group(0) if found else "")
        return "\n".join(out)

    def typed(self, char: str, key: str, im_active=None, **state) -> list[str]:
        held = {"shiftActive": False, "capsActive": False, "ctrlActive": False, "altActive": False, "superActive": False, **state}
        script = "const sent = []; const Hyprland = { dispatch: e => sent.push(e) }; let targetInput = null;\n"
        # imBridge: OskBridge.qml (the seat's input method), absent unless the case names its state.
        script += ("let imBridge = null;\n" if im_active is None else
                   "let imBridge = { active: %s, commit: t => sent.push('commit:' + t) };\n" % json.dumps(im_active))
        script += "".join(f"let {k} = {json.dumps(v)};\n" for k, v in held.items())
        script += self.functions("dispatchChar", "buildMods", "clearTemporaryMods", "chordFor", "shortcutExpr", "sendHyprShortcut")
        script += f"\ndispatchChar({json.dumps(char)}, {json.dumps(key)}); console.log(JSON.stringify(sent))"
        result = subprocess.run(["node", "-e", script], capture_output=True, text=True, timeout=30)
        self.assertEqual(result.returncode, 0, result.stderr)
        return json.loads(result.stdout)

    def test_simultaneous_contacts_and_release(self):
        code = self.functions("modifierName", "beginContacts", "endContacts", "markModifiers", "restoreHeld", "releaseContacts")
        code += """
const assert = require("node:assert/strict")
const keyboardRoot = {ctrlActive:false, altActive:false, superActive:false, shiftActive:false}
const keyAt = point => point.button
const compact = true, Qt={styleHints:{mousePressAndHoldInterval:600}}
let contacts={},touchCount=0,maxConcurrent=0,letters=[]
const ctrl = {key:"Control_L",heldCount:0,clicked(){keyboardRoot.ctrlActive=!keyboardRoot.ctrlActive}}
const c = {key:"c",heldCount:0,clicked(){letters.push(keyboardRoot.ctrlActive?"Ctrl+C":"c");keyboardRoot.ctrlActive=false}}
const first={pointId:7,button:ctrl},second={pointId:2,button:c}
beginContacts([second,first]); assert.equal(maxConcurrent,2)
endContacts([second],false);beginContacts([second]);endContacts([first,second],false)
assert.deepEqual(letters,["Ctrl+C","Ctrl+C"])
assert.equal(keyboardRoot.ctrlActive,false);assert.equal(touchCount,0)
beginContacts([first]);endContacts([first],true);assert.equal(keyboardRoot.ctrlActive,false)
beginContacts([first]);releaseContacts()
assert.equal(ctrl.heldCount,0);assert.equal(keyboardRoot.ctrlActive,false)
let sent=0
const enter={pointId:9,button:{key:"Return",heldCount:0,clicked(){sent++}}}
beginContacts([enter]);endContacts([enter],true);assert.equal(sent,0)
beginContacts([enter]);endContacts([enter],false);assert.equal(sent,1)
"""
        result = subprocess.run(["node", "-e", code], capture_output=True, text=True, timeout=15)
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_compact_layout_and_touch_menus(self):
        shell = ROOT / "usr/share/mios"
        self.assertIn("KeyboardLayout {", (shell / "quickshell/VirtualKeyboard.qml").read_text())
        keys = (shell / "quickshell/KeyboardLayout.qml").read_text()
        host = (shell / "portal/Host.qml").read_text()
        self.assertIn("MultiPointTouchArea {", keys)
        self.assertIn("onCanceled: points => keyboardRoot.endContacts(points, true)", keys)
        self.assertIn("onTouchSelectionMenuRequested:", host)
        self.assertIn("onContextMenuRequested:", host)
        self.assertIn("view.mobileSurface &&", host)
        self.assertIn("mobile_breakpoint=", (ROOT / "usr/bin/mios-portal").read_text())
        self.assertIn("Text.HorizontalFit", keys)

    def test_mobile_dock_reserves_the_keyboard_height(self):
        base = ROOT / "usr/share/mios/quickshell"
        for entry in ("Config.qml", "Nested.qml"):
            self.assertIn("MiOS.Sidebar", (base / entry).read_text())
        dock = (base / "Sidebar.qml").read_text()
        # The text-field keyboard opens over fullscreen too; the mobile toggle keyboard yields to it.
        self.assertIn("keyboardSeat: ((root.mobile && !root.fullscreen) || root.fieldKeyboard) && DockConfig.oskEnabled", dock)
        self.assertIn("compactHeight: theme.dockHeight + keyboardHeight", dock)
        # At output recreation there is no reliable client or active workspace yet.
        seat = dock.split("readonly property bool keyboardSeat:", 1)[1].split("readonly property real compactHeight:", 1)[0]
        self.assertIn("keyboardOpen: keyboardSeat && ((root.mobile && root.oskWanted) || root.fieldKeyboard)", seat)
        self.assertIn("keyboardHeight: keyboardOpen", seat)
        self.assertIn("QS.Quickshell.screens.length === 1", seat)
        self.assertNotIn("toplevels", seat)
        self.assertNotIn("activeWorkspace", seat)
        self.assertIn("dockKeyboardVisible: dock.keyboardHeight > 0", dock)
        # The zone takes the keyboard's target height (windows reflow once); auto-hide reserves it while it is open.
        self.assertIn("reserveNone: (root.autohide && !keyboardOpen) || !visible || root.fullscreen", dock)
        self.assertEqual(dock.count("zoneFor(reserveNone, compactHeight, Glass.gap, ui)"), 2)
        self.assertIn("height: dock.keyboardHeldHeight", dock)
        self.assertIn("Behavior on keyboardReveal", dock)
        self.assertIn("anchors.bottom: tiles.top", dock)
        # The dock's keyboard is the glass VirtualKeyboard; the Stevia keyboard is no longer started next to it.
        self.assertNotIn('"dock", "osk"', dock)
        self.assertNotIn("sm.puri.OSK0", dock)
        self.assertIn("oskShown: dock.toggleKeyboardShown", dock)
        self.assertIn("toggleKeyboardShown: root.oskWanted && !keyboardHeight", dock)
        # An open keyboard (text-field or toggle) adds its height to the expanded dock, capped below the top bar, and the
        # panel ends above the keyboard's visible part, never at the keyboard item (it keeps its height after closing).
        self.assertIn("expandedTarget: Math.min(expandedHeight + keyboardReveal + (toggleKeyboardShown ? DockConfig.oskHeight : 0)", dock)
        self.assertIn("Math.max(0, expandedTarget - compactVisualHeight) * drawerProgress", dock)
        self.assertNotIn("anchors.bottom: mobileKeys.top", dock)
        self.assertIn("anchors.bottomMargin: dock.keyboardReveal", dock)
        # On a short output the window previews give way first, so the tabs stay above the keyboard.
        ex = (base / "DockExpanded.qml").read_text()
        self.assertIn("visible: ex.windows.length > 0 && ex.previewRoom >= DockConfig.previewHeight / 2", ex)
        self.assertIn("height: visible ? Math.min(DockConfig.previewHeight, ex.previewRoom) : 0", ex)

    def test_keys_name_the_active_window(self):
        """The dock around the keyboard takes the keyboard focus, and a key sent to no window goes to the focused surface."""
        dock = (ROOT / "usr/share/mios/quickshell/Sidebar.qml").read_text(encoding="utf-8")
        self.assertIn("keyboardFocus: expanded && !expandedPanel.loginWindow ? WlrKeyboardFocus.Exclusive", dock)
        cases = [
            ("a", "a", {}, "", "a"), ("A", "a", {"shiftActive": True}, "SHIFT", "a"), ("A", "a", {"capsActive": True}, "SHIFT", "a"),
            ("!", "1", {"shiftActive": True}, "SHIFT", "1"), ("@", "@", {"symbolsActive": True}, "SHIFT", "2"),
            ("|", "bar", {}, "SHIFT", "backslash"), ("\\", "backslash", {}, "", "backslash"), ("'", "apostrophe", {}, "", "apostrophe"),
            (" ", "space", {}, "", "space"), ("c", "c", {"ctrlActive": True}, "CTRL", "c"),
            ("C", "c", {"ctrlActive": True, "capsActive": True}, "CTRL", "c"),
            ("C", "c", {"ctrlActive": True, "shiftActive": True}, "CTRL SHIFT", "c"),
            ("_", "minus", {"ctrlActive": True}, "CTRL SHIFT", "minus"),
        ]
        for char, key, state, mods, want in cases:
            with self.subTest(char=char, **state):
                self.assertEqual(self.typed(char, key, **state),
                                 [f'hl.dsp.send_shortcut({{mods = "{mods}", key = "{want}", window = "activewindow"}})'])
                # An input method that is not active (no text field) changes nothing.
                self.assertEqual(self.typed(char, key, im_active=False, **state),
                                 [f'hl.dsp.send_shortcut({{mods = "{mods}", key = "{want}", window = "activewindow"}})'])

    def test_controller_moves_the_highlight_and_never_leaves_the_keyboard(self):
        """mios-inputd routes the d-pad to the keyboard over a text field: it moves the highlight without keyboard focus,
        holds at the top and bottom rows (exitFocus would hand the d-pad back to the window) and wraps within a row."""
        code = self.functions("moveHorizontal", "moveVertical", "navigate", "activateFocused")
        code += """
const assert = require("node:assert/strict")
const key = (x, n) => ({x: x, width: 10, n: n})
const rows = [[key(0,"esc"), key(10,"tab")], [key(0,"1"), key(10,"2"), key(20,"3")], [key(0,"q"), key(10,"w"), key(20,"e")]]
const visibleRows = () => rows
const rowButtons = r => rows[Math.max(0, Math.min(r, rows.length - 1))]
const exitFocus = d => { throw new Error("left the keyboard " + d) }
const width = 30
let cursorRow = 2, cursorCol = 0, clicked = []
let focusedButton = null
const at = () => rows[cursorRow][cursorCol].n
navigate("down"); assert.equal(at(), "q")
navigate("left"); assert.equal(at(), "e")
navigate("up"); assert.equal(at(), "3")
navigate("up"); assert.equal(at(), "tab")
navigate("up"); assert.equal(at(), "tab")
navigate("right"); assert.equal(at(), "esc")
focusedButton = {clicked() { clicked.push(at()) }}
activateFocused(); assert.deepEqual(clicked, ["esc"])
focusedButton = null; activateFocused(); assert.deepEqual(clicked, ["esc"])
"""
        result = subprocess.run(["node", "-e", code], capture_output=True, text=True, timeout=15)
        self.assertEqual(result.returncode, 0, result.stderr)
        layout = (ROOT / "usr/share/mios/quickshell/KeyboardLayout.qml").read_text(encoding="utf-8")
        self.assertIn("if (!activeFocus && !navActive) return null", layout)
        self.assertIn("(keyboardRoot.activeFocus || keyboardRoot.navActive) && keyboardRoot.focusedButton === btn", layout)

    def test_text_goes_through_the_fields_input_method(self):
        """A focused text field holds the input method: plain text is committed through it as labelled (Shift and Caps
        already in the label); a Ctrl/Alt/Super chord is still a shortcut to the window."""
        for char, key, state in [("a", "a", {}), ("A", "a", {"shiftActive": True}), ("é", "eacute", {}), (" ", "space", {}),
                                 ("!", "1", {"shiftActive": True})]:
            with self.subTest(char=char, **state):
                self.assertEqual(self.typed(char, key, im_active=True, **state), [f"commit:{char}"])
        self.assertEqual(self.typed("c", "c", im_active=True, ctrlActive=True),
                         ['hl.dsp.send_shortcut({mods = "CTRL", key = "c", window = "activewindow"})'])


@unittest.skipUnless(shutil.which("node"), "node is not installed")
class AppList(unittest.TestCase):
    """The app drawer and the search show an app once, although its package brings an entry of its own."""

    def test_an_app_is_shown_once(self):
        shell = ROOT / "usr/share/mios/quickshell"
        source = (shell / "AppLaunch.qml").read_text(encoding="utf-8")
        choices = re.search(r"^    function choices\(.*?^    \}$", source, re.S | re.M).group(0)
        apps = [{"id": i, "name": n, "noDisplay": i == "hidden"} for i, n in (
            ("app.zen_browser.zen", "Zen Browser"), ("mios-zen", "Zen Browser"), ("hidden", "Hidden"),
            ("org.gnome.Nautilus", "Files"), ("org.gnome.Nautilus.Devel", "Files"), ("org.one", "Notes"), ("org.two", "Notes"))]
        script = f"""const DockLamp = {{isPinned: (e, pinned) => pinned.includes(e.id), canonAppId: e => e.id,
                desktopVisible: () => true}};
            {choices}
            console.log(JSON.stringify(choices({json.dumps(apps)}, ["app.zen_browser.zen", "org.gnome.Nautilus.Devel"]).map(e => e.id)))"""
        result = subprocess.run(["node", "-e", script], capture_output=True, text=True, timeout=30)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(result.stdout), ["mios-zen", "org.gnome.Nautilus.Devel", "org.one", "org.two"])
        # the drawer reads the same choices through DockLamp, which adds the mesh services
        self.assertIn("AppLaunch.choices(entries, pinned)", (shell / "DockLamp.qml").read_text(encoding="utf-8"))
        for view, reader in (("Search.qml", "AppLaunch.choices"), ("Sidebar.qml", "DockLamp.catalogApplications")):
            text = (shell / view).read_text(encoding="utf-8")
            self.assertIn(reader + "(QS.DesktopEntries.applications.values", text)
            self.assertNotIn("applications.values.filter", text)


KEYBOARD_PROBE = r"""
import json, os, sys, tempfile, shutil
os.environ.setdefault("QT_QPA_PLATFORM", "offscreen")
try:
    from PySide6.QtCore import QMetaObject, QUrl, Q_ARG, Q_RETURN_ARG
    from PySide6.QtGui import QGuiApplication
    from PySide6.QtQml import QQmlComponent, QQmlEngine
except ImportError as e:
    print(json.dumps({"skip": str(e)})); sys.exit(0)
d = tempfile.mkdtemp(prefix="mios-osk-keys-")
shutil.copy(sys.argv[1], os.path.join(d, "KeyboardLayout.qml"))
files = {
    "qmldir": "singleton Glass 1.0 Glass.qml\n",
    "Glass.qml": "pragma Singleton\nimport QtQuick\nQtObject { readonly property real inset: 8; function cornerFor(h) { return h / 2 } }\n",
    "Theme.qml": "import QtQuick\nQtObject { property real appIcon: 48; property color accent; property color bg; property color cursor;"
                 " property color fg; property string fontFamily; property real hoverOpacity; property color outlineColor;"
                 " property real outlineOpacity; property real panelOpacity; property real selectionOpacity; property color warning;"
                 " function withAlpha(c, a) { return c } }\n",
    "GlassSurface.qml": "import QtQuick\nRectangle { property bool specular; property bool hairline; property color borderColor }\n",
    "Host.qml": "import QtQuick\nItem { id: host; width: 1600; height: 360\n KeyboardLayout { id: k; anchors.fill: parent }\n"
                " function setState(w, sym, shift) { host.width = w; k.symbolsActive = sym; k.shiftActive = shift }\n"
                " function dump() { return JSON.stringify(k.visibleRows().map(r => r.map(b => [b.text, b.key]))) }\n"
                " function park(r, c) { k.navActive = true; k.cursorRow = r; k.cursorCol = c; return k.focusedButton ? k.focusedButton.key : '' }\n"
                " function nav(on) { k.navActive = on; return k.focusedButton ? k.focusedButton.text : '' }\n"
                " function show(on) { k.visible = on; k.navActive = true; return k.focusedButton ? k.focusedButton.text : '' } }\n",
}
for name, text in files.items():
    open(os.path.join(d, name), "w").write(text)
app = QGuiApplication([])
engine = QQmlEngine()
component = QQmlComponent(engine, QUrl.fromLocalFile(os.path.join(d, "Host.qml")))
host = component.create()
if host is None:
    print(json.dumps({"error": component.errorString()})); sys.exit(1)
call = lambda name, *a: QMetaObject.invokeMethod(host, name, Q_RETURN_ARG("QVariant"), *[Q_ARG("QVariant", x) for x in a])
out = {"states": {}}
for width, layout in ((1600, "wide"), (400, "compact")):
    for sym in (False, True):
        for shift in (False, True):
            call("setState", width, sym, shift)
            app.processEvents()
            out["states"][f"{layout} {'symbols' if sym else 'letters'} {'shift' if shift else 'plain'}"] = json.loads(call("dump"))
call("setState", 1600, False, False)
app.processEvents()
out["parked"] = call("park", 3, 12)
call("nav", False)
out["opened"] = call("nav", True)
call("park", 4, 3)
call("show", False)
out["shown"] = call("show", True)
print(json.dumps(out))
"""


class KeyboardKeys(unittest.TestCase):
    """Kabu, Dec 22: the MiOS keyboard showed Alt three times and repeated Super, Ctrl, Tab, Shift, Backspace, - and /,
    taking space a phone or a dock cannot spare; and the controller's first Cross typed Enter because the highlight sat
    where the last use left it. The real KeyboardLayout.qml runs offscreen against stub Theme/Glass parts."""

    MODIFIERS = ("Alt_", "Super_", "Control_", "Shift_")

    def test_each_modifier_is_declared_once(self):
        layout = (ROOT / "usr/share/mios/quickshell/KeyboardLayout.qml").read_text(encoding="utf-8")
        for name in self.MODIFIERS:
            self.assertEqual(len(re.findall(rf'key: "{name}[LR]"', layout)), 1, name)
        self.assertEqual(len(re.findall(r'key: "Tab"', layout)), 1, "Tab")

    @classmethod
    def probe(cls) -> dict:
        if not hasattr(cls, "_probe"):
            if importlib.util.find_spec("PySide6") is None:
                raise unittest.SkipTest("PySide6 is not installed")
            r = subprocess.run(["python3", "-c", KEYBOARD_PROBE, str(ROOT / "usr/share/mios/quickshell/KeyboardLayout.qml")],
                               capture_output=True, text=True, timeout=60)
            if r.returncode != 0 or not r.stdout.strip():
                raise AssertionError(r.stdout + r.stderr)
            cls._probe = json.loads(r.stdout.strip().splitlines()[-1])
        if "skip" in cls._probe:
            raise unittest.SkipTest(cls._probe["skip"])
        return cls._probe

    def test_no_key_repeats_in_any_layout_state(self):
        for state, rows in self.probe()["states"].items():
            with self.subTest(state=state):
                labels = [t for row in rows for t, _ in row]
                self.assertEqual(sorted(l for l in set(labels) if labels.count(l) > 1), [], rows)
                keys = [k for row in rows for _, k in row]
                for name in self.MODIFIERS:
                    self.assertLessEqual(sum(k.startswith(name) for k in keys), 1, (name, rows))

    def test_every_printable_character_stays_reachable(self):
        states = self.probe()["states"]
        printable = {chr(c) for c in range(33, 127)}
        for layout in ("wide", "compact"):
            with self.subTest(layout=layout):
                shown = {t for name, rows in states.items() if name.startswith(layout) for row in rows for t, _ in row}
                self.assertEqual(sorted(printable - shown), [])
                self.assertIn("Space", shown)

    def test_the_android_portal_keyboard_has_the_same_symbol_layer(self):
        """The Portal app's keyboard is the compact layout of this one (MiOSKeyboardView.java): same symbol rows."""
        java = (ROOT / "tools/mios-portal-app/app/src/main/java/io/mios/portal/MiOSKeyboardView.java").read_text(encoding="utf-8")
        def array(name):
            body = re.search(rf"String\[\] {name} = \{{(.*?)\}};", java).group(1)
            return [json.loads(x) for x in re.findall(r'"(?:\\.|[^"\\])*"', body)]
        rows = self.probe()["states"]["compact symbols plain"]
        qml = [[t for t, k in row if t not in ("⇧", "⌫")] for row in rows[2:5]]
        self.assertEqual([array("SYMBOLS_1"), array("SYMBOLS_2"), array("SYMBOLS_3")], qml)
        self.assertNotIn("SYMBOL_NUMBER_ROW", java)

    def test_the_highlight_starts_on_a_letter_each_time_the_keyboard_opens(self):
        p = self.probe()
        self.assertEqual(p["parked"], "Return", "the probe parks the highlight on Enter first")
        self.assertEqual(p["opened"], "q")
        self.assertEqual(p["shown"], "q")


@unittest.skipUnless(shutil.which("hyprlock"), "hyprlock is not installed")
class LockScreen(unittest.TestCase):
    """hyprlock reads its configuration first and exits without one, so the lock button would do nothing."""

    def test_the_locker_finds_a_configuration_it_accepts(self):
        self.assertEqual(SSOT["desktop"]["topbar"]["commands"]["lock"], "hyprlock")
        with tempfile.TemporaryDirectory(prefix="mios-lock-") as home:  # no compositor here: it stops after reading it
            env = {"PATH": "/usr/bin", "HOME": home, "XDG_RUNTIME_DIR": home, "XDG_CONFIG_DIRS": str(ROOT / "etc/xdg")}
            result = subprocess.run(["timeout", "10", "hyprlock"], env=env, capture_output=True, text=True, timeout=20,
                                    preexec_fn=lambda: resource.setrlimit(resource.RLIMIT_CORE, (0, 0)))
        said = result.stdout + result.stderr
        self.assertIn("Couldn't connect to a wayland compositor", said)
        self.assertNotIn("Config", said)


class LockingOnRequest(unittest.TestCase):
    """The session locks when logind asks it to and before the machine sleeps; hypridle is what listens."""

    def test_the_lock_programs_are_installed_and_started(self):
        self.assertLessEqual({"hyprlock", "hypridle"}, set(SSOT["packages"]["hyprland"]["pkgs"]))
        self.assertIn("hypridle.service", SSOT["user_units"]["mios-desktop.target"]["Unit"]["Wants"].split())

    @unittest.skipUnless(shutil.which("hypridle"), "hypridle is not installed")
    def test_the_listener_finds_a_configuration_that_starts_the_locker(self):
        with tempfile.TemporaryDirectory(prefix="mios-idle-") as home:  # no compositor here: it stops after reading it
            env = {"PATH": "/usr/bin", "HOME": home, "XDG_RUNTIME_DIR": home, "XDG_CONFIG_DIRS": str(ROOT / "etc/xdg")}
            result = subprocess.run(["timeout", "10", "hypridle"], env=env, capture_output=True, text=True, timeout=20)
        said = result.stdout + result.stderr
        self.assertIn("Couldn't connect to a wayland compositor", said)
        # "No rules configured" is right: it locks on request, not after a while.
        errors = re.search(r"Config has errors:\n(.*?)\nProceeding", said, re.S)
        self.assertEqual(errors.group(1) if errors else "No rules configured", "No rules configured")
        settings = dict(re.findall(r"^\s*(\w+) = (.*)$", (ROOT / "etc/xdg/hypr/hypridle.conf").read_text(encoding="utf-8"), re.M))
        self.assertTrue(settings["lock_cmd"].endswith("|| " + SSOT["desktop"]["topbar"]["commands"]["lock"]))
        # Sleep and the assistant ask from outside the session on the screen: without "auto" logind finds no session to lock.
        self.assertEqual({settings["before_sleep_cmd"], SSOT["recipes"]["lock-screen"]["linux"]}, {"loginctl lock-session auto"})


class Launchers(unittest.TestCase):
    """The drawer's MiOS tiles have a picture and open something a person can read."""

    @unittest.skipUnless(os.path.isdir("/usr/share/icons/AdwaitaLegacy"), "the icon theme is not installed")
    def test_every_icon_is_in_the_installed_icon_theme(self):
        themes = [pathlib.Path("/usr/share/icons", name) for name in (SSOT["appearance"]["icon_theme"], "AdwaitaLegacy", "hicolor")]
        have = {path.stem for theme in themes for path in theme.rglob("*.*")}
        from_the_app = {"cockpit"}  # the program's own package brings it, as a Flatpak app ID does
        missing = [(name, entry["icon"]) for name, entry in SSOT["desktop"]["launchers"].items()
                   if isinstance(entry, dict) and "icon" in entry and entry["icon"] not in have | from_the_app
                   and "/" not in entry["icon"] and "." not in entry["icon"]]
        self.assertEqual(missing, [])

    def test_a_service_tile_opens_a_page_not_an_api(self):
        self.assertEqual([name for name, entry in SSOT["desktop"]["launchers"].items()
                          if isinstance(entry, dict) and str(entry.get("path", "")).startswith("/v1")], [])


@unittest.skipUnless(shutil.which("quickshell"), "Quickshell is not installed")
class AdministratorPrompt(unittest.TestCase):
    """The shell's polkit agent and password dialog, run off screen in an ordinary window with a made-up request."""

    AGENT = """QtObject {
        id: agent
        property bool isActive: true
        property QtObject flow: QtObject {
            property var identities: [{id: 4242, string: "wheel", isGroup: true}, {id: 1, string: "other", isGroup: false},
                                      {id: 4242, string: "renamed", isGroup: false}]
            property var selectedIdentity: identities[1]
            signal authenticationFailed()
            onSelectedIdentityChanged: { failed = true; authenticationFailed() }  // what Quickshell does: the first session ends
            property string message: "Install software"
            property string supplementaryMessage: ""
            property bool responseVisible: false
            property bool failed: false
            function submit(secret) {
                console.warn("ANSWER", selectedIdentity.string, secret)
                if (secret === "wrong") authenticationFailed()
            }
            function cancelAuthenticationRequest() { console.warn("CANCELLED") }
        }
    }"""

    def run_shell(self, body: str, **env) -> str:
        with tempfile.TemporaryDirectory(prefix="mios-prompt-") as tmp:
            home = pathlib.Path(tmp)
            runtime = home / "4242"  # the user's number, as in /run/user/<uid>
            runtime.mkdir(mode=0o700)
            shutil.copytree(ROOT / "usr/share/mios/quickshell", home / "qs")
            dialog, polkit = home / "qs/SecretPrompt.qml", home / "qs/PolkitPrompt.qml"
            text = re.sub(r"^    (WlrLayershell\.|exclusionMode|anchors \{ top).*\n", "", dialog.read_text(), flags=re.M)
            text = text.replace("PanelWindow {", "FloatingWindow {\n    property alias input: passwordInput", 1)
            dialog.write_text(text)
            if polkit.exists():
                text = polkit.read_text().replace("PolkitAgent { id: agent }", self.AGENT)
                polkit.write_text(text.replace("QS.LazyLoader {", "property alias dialog: shown\n    QS.LazyLoader {\n        id: shown"))
            (home / "qs/shell.qml").write_text("import QtQuick\nimport Quickshell as QS\nQS.ShellRoot {\n" + body + "\n}\n")
            result = subprocess.run(["timeout", "15", "quickshell", "--no-color", "-p", str(home / "qs/shell.qml")],
                                    env={"PATH": "/usr/bin", "HOME": tmp, "XDG_RUNTIME_DIR": str(runtime), "QT_QPA_PLATFORM": "offscreen",
                                         "QT_QUICK_BACKEND": "software", "USER": "me", **env},
                                    capture_output=True, text=True, timeout=30)
            return result.stdout + result.stderr

    def test_a_request_for_an_administrator_asks_for_the_users_password(self):
        config = (ROOT / "usr/share/mios/quickshell/Config.qml").read_text(encoding="utf-8")
        loader = re.search(r"QS\.LazyLoader \{ (.*PolkitPrompt\.qml.*) \}", config)
        self.assertIsNotNone(loader, "the shell does not load a polkit agent")
        said = self.run_shell("QS.LazyLoader { id: agent; " + loader.group(1) + """ }
            Timer { running: true; repeat: true; interval: 300; onTriggered: {
                const dialog = agent.item ? agent.item.dialog.item : null
                if (!dialog) return
                const show = () => console.warn("SHOWN [" + dialog.promptMessage.replace(/\\n/g, " ") + "] [" + dialog.problem + "]")
                const answer = secret => { dialog.input.text = secret; dialog.submitSecret() }
                show()
                answer("wrong")
                show()
                answer("pw")
                show()
                dialog.cancelPrompt()
                Qt.quit()
            } }""")
        asked = "SHOWN [Install software  Password of renamed:] "
        self.assertEqual([line[line.index("SHOWN"):] for line in said.splitlines() if "SHOWN" in line],
                         [asked + "[]", asked + "[That password was not accepted. Try again.]", asked + "[]"], said)
        self.assertIn("ANSWER renamed pw", said)
        self.assertIn("CANCELLED", said)

    def test_the_dialog_takes_typing_and_returns_the_answer_in_its_private_file(self):
        self.assertIn("keyboardFocus: WlrKeyboardFocus.Exclusive",
                      (ROOT / "usr/share/mios/quickshell/SecretPrompt.qml").read_text(encoding="utf-8"))
        with tempfile.NamedTemporaryFile(prefix="mios-reply-") as reply:
            said = self.run_shell("""SecretPrompt { id: dialog }
                Timer { running: true; interval: 500; onTriggered: { dialog.input.text = "pw"; dialog.submitSecret() } }""",
                                  MIOS_SECRET_PROMPT_REPLY=reply.name)
            self.assertEqual(pathlib.Path(reply.name).read_text(), "pw", said)


class Packages(unittest.TestCase):
    def test_the_compositor_finds_its_dialog_program(self):
        """Hyprland looks for hyprland-dialog at every start and puts a warning on screen when it is missing."""
        self.assertIn("hyprland-guiutils", SSOT["packages"]["hyprland"]["pkgs"])


class ShellParts(unittest.TestCase):
    """Every part of the shell can be reached, and the bar's menu can show and hide each item it has."""

    QML = ROOT / "usr/share/mios/quickshell"
    ENTRIES = {"Config", "Nested", "SecretPrompt",  # each started on its own
               "PortalData"}  # the native portal client that no panel uses yet

    def test_every_component_is_loaded_by_the_shell(self):
        parts = {path.stem: re.sub(r"//[^\n]*", "", path.read_text(encoding="utf-8")) for path in self.QML.glob("*.qml")}
        seen, queue = set(), list(self.ENTRIES)
        while queue:
            name = queue.pop()
            if name not in seen:
                seen.add(name)
                queue += [other for other in parts if re.search(rf"\b{other}\b", parts[name])]
        self.assertEqual(set(parts) - seen, set())

    def test_the_bar_items_agree(self):
        shown = {key for path in self.QML.glob("*.qml") for key in re.findall(r'shown\("(\w+)"\)', path.read_text(encoding="utf-8"))}
        menu = set(re.findall(r'\{key: "(\w+)", label:', (self.QML / "Config.qml").read_text(encoding="utf-8")))
        items = (ROOT / "src/mios-rs/miosd/src/main.rs").read_text(encoding="utf-8")
        accepted = set(re.findall(r'"(\w+)"', re.search(r"pub const ITEMS: &\[&str\] = &\[(.*?)\];", items, re.S).group(1)))
        declared = set(SSOT["desktop"]["topbar"]["visibility"])
        self.assertIn("notifications", shown)
        self.assertEqual((menu - accepted, declared - menu, menu - declared), (set(), set(), set()))


if __name__ == "__main__":
    unittest.main()
