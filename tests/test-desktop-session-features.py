#!/usr/bin/env python3
# AI-hint: What a person at a MiOS desktop has to find working: the system dconf defaults (font, cursor, window buttons)
#          reach GTK apps, the default cursor theme is the MiOS one, Steam's
#          pop-ups become MiOS notifications, the desktop target starts every service that belongs to it, the on-screen
#          keyboard types and the lock screen comes up. Each case runs the real install stage or program in private and reads the result the way an application does.
# AI-related: automation/10-locale-theme.sh, automation/57-gnome.sh, etc/dconf/db/local.d/00-mios-theme, usr/share/mios/mios.toml, usr/libexec/mios/mios-steam-notify-bridge, usr/share/mios/quickshell/VirtualKeyboard.qml, usr/share/mios/theme/templates/hyprlock.conf.tmpl
# AI-functions: Sandbox, SystemThemeDefaults, SessionEnvironment, FlatpakEnvironment, SteamNotifications, SessionServices, OnScreenKeyboard, LockScreen, LockingOnRequest, Launchers, AdministratorPrompt, Packages, ShellParts
import importlib.machinery
import importlib.util
import json
import os
import pathlib
import re
import resource
import shutil
import subprocess
import tempfile
import tomllib
import unittest
import unittest.mock

ROOT = pathlib.Path(__file__).resolve().parents[1]
SSOT = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))


def load(name: str):
    """A program of usr/libexec/mios as a module."""
    loader = importlib.machinery.SourceFileLoader(name.replace("-", "_"), str(ROOT / "usr/libexec/mios" / name))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module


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
        # ... and everything the theme renderer sets at a login: a new user and the login screen get the same.
        wanted.update({f"/org/gnome/desktop/interface/{key}": value.strip("'")
                       for key, value in load("mios-theme-render").desktop_settings(SSOT).items()})
        for key, value in wanted.items():
            with self.subTest(key=key):
                read = self.run_in(["dconf", "read", key], binds, {"XDG_CONFIG_HOME": "/tmp/none"})
                self.assertEqual(read.stdout.strip().strip("'"), value, read.stderr)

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
        """With GTK_THEME set, libadwaita leaves out its own style: no MiOS colours, small headings, old buttons.
        With ADW_DEBUG_COLOR_SCHEME it stays dark or light, whatever the settings say."""
        files = [*(ROOT / "usr/lib/environment.d").glob("*.conf"), ROOT / "var/lib/flatpak/overrides/global",
                 ROOT / "automation/10-locale-theme.sh",
                 *(ROOT / "usr/libexec/mios" / name for name in ("mios-flatpak-init", "mios-gui-launch"))]
        setters = [str(p) for p in files if re.search(r"^(?!\s*#).*\b(GTK_THEME|ADW_DEBUG_COLOR_SCHEME)=[\w\"$]", p.read_text(encoding="utf-8"), re.M)]
        self.assertEqual(setters, [])

    def test_the_first_programs_of_a_session_have_the_mios_cursor(self):
        env = dict(re.findall(r"^(XCURSOR_\w+)=(.*)$", (ROOT / "usr/lib/environment.d/50-mios.conf").read_text(encoding="utf-8"), re.M))
        cursor = SSOT["theme"]["cursor_linux"]
        self.assertEqual(env, {"XCURSOR_THEME": cursor["theme"], "XCURSOR_SIZE": str(cursor["size"])})

    def test_a_changed_setting_reaches_every_program(self):
        unit = (ROOT / "usr/lib/systemd/user/mios-shell-settings.service").read_text(encoding="utf-8")
        self.assertRegex(unit, r"(?m)^ExecStart=/usr/libexec/mios/mios-theme-render --gtk --qt --settings$")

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


@unittest.skipUnless(shutil.which("bwrap"), "bubblewrap is not installed")
class FlatpakEnvironment(Sandbox):
    """How sandboxed apps draw: the newest way on a PC, the one that works on WSLg."""

    OLD = ("# a note of the owner\n[Context]\nsockets=x11;\n\n[Environment]\nGSK_RENDERER=ngl\nGDK_BACKEND=x11\n"
           "GDK_VULKAN_DISABLE=1\nMY_OWN=1\n")

    def environment(self, kernel: str) -> dict[str, dict[str, str]]:
        overrides = self.base / "overrides"
        overrides.mkdir()
        (overrides / "global").write_text(self.OLD)
        (overrides / "org.gnome.Epiphany").write_text("[Context]\n\n[Environment]\nGDK_BACKEND=x11\n")
        version = self.base / "version"
        version.write_text(f"Linux version 7.0 ({kernel})\n")
        (self.bin / "flatpak").symlink_to("/usr/bin/false")  # `flatpak override` would drop the notes of the file
        result = self.run_in(["bash", "/tmp/tree/usr/libexec/mios/mios-flatpak-overrides-apply", "--environment"],
                             {"/var/lib/flatpak/overrides": overrides, "/proc/version": version,
                              "/usr/share/mios/mios.toml": ROOT / "usr/share/mios/mios.toml"},
                             {"MIOS_HOST_TOML": "/nonexistent", "MIOS_USER_TOML": "/nonexistent"})
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        text = (overrides / "global").read_text()
        self.assertIn("# a note of the owner\n", text)
        self.assertIn("\nsockets=x11;\nunset-environment=GTK_THEME;ADW_DEBUG_COLOR_SCHEME;\n", text)
        return {path.name: dict(re.findall(r"^(\w+)=(.*)$", path.read_text().partition("[Environment]")[2], re.M))
                for path in overrides.iterdir()}

    def test_apps_draw_the_newest_way_on_a_pc(self):
        env = self.environment("gcc")
        self.assertEqual(env["global"]["MY_OWN"], "1")
        self.assertEqual(env["global"]["PLASMA_INTEGRATION_USE_PORTAL"], "1")  # or KDE's file dialog sees only the sandbox
        for name in ("GSK_RENDERER", "GDK_BACKEND", "GDK_VULKAN_DISABLE", "LIBGL_ALWAYS_SOFTWARE", "ADW_DEBUG_COLOR_SCHEME"):
            self.assertNotIn(name, env["global"])
        self.assertNotIn("org.gnome.Epiphany", env)  # it had nothing but the old WSLg values
        # Chrome takes the GTK colours only on a desktop it knows.
        self.assertIn("GNOME", env["com.google.ChromeDev"]["XDG_CURRENT_DESKTOP"].split(":"))
        self.assertEqual(env["global"]["XCURSOR_THEME"], SSOT["theme"]["cursor_linux"]["theme"])

    def test_apps_draw_the_safe_way_on_wslg(self):
        env = self.environment("microsoft-standard-WSL2")
        self.assertEqual((env["global"]["GSK_RENDERER"], env["global"]["GDK_BACKEND"]), ("cairo", "x11"))
        self.assertEqual(env["org.gnome.Epiphany"]["WEBKIT_DISABLE_DMABUF_RENDERER"], "1")


@unittest.skipUnless(shutil.which("bwrap"), "bubblewrap is not installed")
class FlatpakInit(Sandbox):
    """mios-flatpak-init applies the environment last: `flatpak override` writes the whole file again."""

    # What `flatpak override` writes: the whole file again, with variables the environment removes.
    FLATPAK = ("#!/bin/sh\n[ \"$1\" = override ] || exit 0\nprintf '[Context]\\nfilesystems=xdg-documents;\\n\\n"
               "[Environment]\\nGTK_THEME=Adwaita:dark\\nGDK_VULKAN_DISABLE=1\\n' > /var/lib/flatpak/overrides/global\n")

    def start(self, global_file: str | None) -> str:
        flatpak = self.base / "flatpak"
        (flatpak / "overrides").mkdir(parents=True)
        if global_file is not None:
            (flatpak / "overrides/global").write_text(global_file)
        (self.bin / "flatpak").write_text(self.FLATPAK)
        (self.bin / "flatpak").chmod(0o755)
        self.stub("logger")
        version = self.base / "version"
        version.write_text("Linux version 7.0 (gcc)\n")
        result = self.run_in(["bash", "/tmp/tree/usr/libexec/mios/mios-flatpak-init"],
                             {"/var/lib/flatpak": flatpak, "/proc/version": version,
                              "/usr/share/mios/mios.toml": ROOT / "usr/share/mios/mios.toml"},
                             {"MIOS_HOST_TOML": "/nonexistent", "MIOS_USER_TOML": "/nonexistent"})
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        return (flatpak / "overrides/global").read_text()

    def assert_environment(self, text: str) -> None:
        self.assertIn("# MiOS-managed: applied by /usr/libexec/mios/mios-flatpak-init\n", text)
        environment = dict(re.findall(r"^(\w+)=(.*)$", text.partition("[Environment]")[2], re.M))
        self.assertEqual(environment.get("PLASMA_INTEGRATION_USE_PORTAL"), "1", text)
        for name in ("GTK_THEME", "GDK_VULKAN_DISABLE"):
            self.assertNotIn(name, environment, text)

    def test_a_new_machine_gets_the_environment_after_flatpak_override(self):
        self.assert_environment(self.start(None))

    def test_a_machine_set_up_before_gets_the_environment_at_every_start(self):
        self.assert_environment(self.start("# MiOS-managed: applied by /usr/libexec/mios/mios-flatpak-init\n"
                                           "[Context]\nfilesystems=xdg-documents;\n\n[Environment]\nGTK_THEME=Adwaita:dark\n"))


class SteamNotifications(unittest.TestCase):
    """The Steam bridge replaces Steam's own pop-up window with a MiOS notification, then closes that window."""

    def test_the_steam_popup_is_closed_with_a_dispatch_the_compositor_accepts(self):
        path = str(ROOT / "usr/libexec/mios/mios-steam-notify-bridge")
        spec = importlib.util.spec_from_loader("steam_bridge", importlib.machinery.SourceFileLoader("steam_bridge", path))
        bridge = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(bridge)
        sent = []

        def record(argv, **_):
            sent.append(argv)
            return subprocess.CompletedProcess(argv, 0, "[]", "")

        with unittest.mock.patch.object(bridge.subprocess, "run", record):
            bridge.handle_event("openwindow>>55a8e1b20,1,steam,notificationtoasts_48_desktop")
            bridge.handle_event('openwindow>>1"})os.exit(),1,steam,notificationtoasts_48_desktop')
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

    @unittest.skipUnless(shutil.which("hyprctl"), "the compositor is not installed")
    def test_the_shell_is_skipped_while_no_compositor_runs(self):
        """Exit codes 1 to 254 of ExecCondition skip the unit; anything else starts it or counts as a failure to retry."""
        condition = SSOT["user_units"]["mios-shell.service"]["Service"].get("ExecCondition", "/usr/bin/true").split()
        with tempfile.TemporaryDirectory(prefix="mios-no-session-") as runtime:
            ended = {"PATH": "/usr/bin", "XDG_RUNTIME_DIR": runtime, "HYPRLAND_INSTANCE_SIGNATURE": "ended_1_1"}
            for env in (ended, {"PATH": "/usr/bin", "XDG_RUNTIME_DIR": runtime}):
                self.assertIn(subprocess.run(condition, env=env, capture_output=True, timeout=20).returncode, range(1, 255))

    @unittest.skipUnless(os.access("/usr/libexec/ibus-portal", os.X_OK) and shutil.which("dbus-run-session"),
                         "IBus or dbus-run-session is not installed")
    def test_the_ibus_portal_finds_a_daemon_in_the_session(self):
        started = [unit["Service"] for name, unit in SSOT["user_units"].items()
                   if name in SSOT["user_units"]["mios-desktop.target"]["Unit"]["Wants"].split()
                   and unit.get("Service", {}).get("BusName") == "org.freedesktop.IBus"]
        daemon = started[0]["ExecStart"] if started else ":"
        script = f"""{daemon} &
trap 'kill $! 2>/dev/null' EXIT
for _ in $(seq 50); do
    busctl --user status org.freedesktop.portal.IBus >/dev/null 2>&1 && break
    sleep 0.1
done
busctl --user status org.freedesktop.portal.IBus >/dev/null 2>&1 || /usr/libexec/ibus-portal
"""
        with tempfile.TemporaryDirectory(prefix="mios-ibus-") as home:
            env = {"PATH": "/usr/bin", "HOME": home, "XDG_RUNTIME_DIR": home, "WAYLAND_DISPLAY": "wayland-none",
                   "XDG_SESSION_TYPE": "wayland"}
            result = subprocess.run(["timeout", "20", "dbus-run-session", "--", "bash", "-c", script],
                                    env=env, capture_output=True, text=True, timeout=30)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)


@unittest.skipUnless(shutil.which("node"), "node is not installed")
class OnScreenKeyboard(unittest.TestCase):
    """The on-screen keyboard types into other applications; the shell's own functions run here under node."""

    def functions(self, *names: str) -> str:
        text = (ROOT / "usr/share/mios/quickshell/VirtualKeyboard.qml").read_text(encoding="utf-8")
        out = []
        for name in names:
            found = re.search(rf"^    function {name}\(.*?^    \}}$", text, re.S | re.M)
            out.append(found.group(0) if found else "")
        return "\n".join(out)

    def typed(self, char: str, key: str, **state) -> list[str]:
        held = {"shiftActive": False, "capsActive": False, "ctrlActive": False, "altActive": False, "superActive": False, **state}
        script = "const sent = []; const Hyprland = { dispatch: e => sent.push(e) }; let targetInput = null;\n"
        script += "".join(f"let {k} = {json.dumps(v)};\n" for k, v in held.items())
        script += self.functions("dispatchChar", "buildMods", "clearTemporaryMods", "chordFor", "shortcutExpr", "sendHyprShortcut")
        script += f"\ndispatchChar({json.dumps(char)}, {json.dumps(key)}); console.log(JSON.stringify(sent))"
        result = subprocess.run(["node", "-e", script], capture_output=True, text=True, timeout=30)
        self.assertEqual(result.returncode, 0, result.stderr)
        return json.loads(result.stdout)

    def test_keys_name_the_active_window(self):
        """The dock around the keyboard takes the keyboard focus, and a key sent to no window goes to the focused surface."""
        dock = (ROOT / "usr/share/mios/quickshell/Sidebar.qml").read_text(encoding="utf-8")
        self.assertIn("keyboardFocus: expanded ? WlrKeyboardFocus.Exclusive", dock)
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
        script = f"""const DockLamp = {{isPinned: (e, pinned) => pinned.includes(e.id)}};
            {choices}
            console.log(JSON.stringify(choices({json.dumps(apps)}, ["app.zen_browser.zen", "org.gnome.Nautilus.Devel"]).map(e => e.id)))"""
        result = subprocess.run(["node", "-e", script], capture_output=True, text=True, timeout=30)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(result.stdout), ["mios-zen", "org.gnome.Nautilus.Devel", "org.one", "org.two"])
        for view in ("Search.qml", "Sidebar.qml"):
            text = (shell / view).read_text(encoding="utf-8")
            self.assertIn("AppLaunch.choices(QS.DesktopEntries.applications.values", text)
            self.assertNotIn("applications.values.filter", text)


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
        shown = {key for path in self.QML.glob("*.qml") for key in re.findall(r'(?:shown|fits)\("(\w+)"\)', path.read_text(encoding="utf-8"))}
        menu = set(re.findall(r'\{key: "(\w+)", label:', (self.QML / "Config.qml").read_text(encoding="utf-8")))
        items = (ROOT / "src/mios-rs/miosd/src/main.rs").read_text(encoding="utf-8")
        accepted = set(re.findall(r'"(\w+)"', re.search(r"pub const ITEMS: &\[&str\] = &\[(.*?)\];", items, re.S).group(1)))
        declared = set(SSOT["desktop"]["topbar"]["visibility"])
        self.assertIn("notifications", shown)
        self.assertEqual((menu - accepted, declared - menu, menu - declared), (set(), set(), set()))


if __name__ == "__main__":
    unittest.main()
