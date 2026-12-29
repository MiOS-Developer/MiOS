#!/usr/bin/env python3
"""Independent OSK QA matrix for PR #1006. Test-only; does not edit OSK source.

Disposable nested compositor sessions exercise GTK, Qt, Chromium, XWayland,
password, terminal, native IM priority, and fallback admission. Field contents
are never read. Live inputd is never restarted. Host uinput is never created.
Unsupported focused-editable behaviour fails rather than skipping.
"""
from __future__ import annotations

import importlib.util
import json
import os
import pathlib
import shutil
import subprocess
import sys
import time
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
FIX = ROOT / "tests/fixtures/osk-qa-matrix"
sys.path.insert(0, str(FIX))
import session as oskqa  # noqa: E402

HELPER = ROOT / "usr/libexec/mios/mios-osk-focus.py"
INPUTD = pathlib.Path(os.environ.get("MIOS_INPUTD_BIN", "/usr/libexec/mios/mios-inputd"))
QML = shutil.which("qml") or "/usr/lib64/qt6/bin/qml"


def _load_helper():
    spec = importlib.util.spec_from_file_location("osk_focus", HELPER)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


FOCUS = _load_helper()


def _states(app, **want):
    hits = []
    for node in app["nodes"]:
        if all(node.get(k) == v if k == "role" else want[k] in node["states"] for k, v in want.items() if k != "states"):
            if "role" in want and node["role"] != want["role"]:
                continue
            if "states" in want and not all(s in node["states"] for s in want["states"]):
                continue
            hits.append(node)
    return hits


def _has(app, role=None, states=()):
    for node in app["nodes"]:
        if role is not None and node["role"] != role:
            continue
        if all(s in node["states"] for s in states):
            return node
    return None


class PrivacyAndPolicyTests(unittest.TestCase):
    def test_helper_never_reads_field_contents(self):
        text = HELPER.read_text()
        for banned in ("GetText", "GetItems", "GetName", "get_text"):
            self.assertNotIn(banned, text)
        self.assertIn("GetConnectionUnixProcessID", text)
        self.assertIn("object:state-changed:focused", text)

    def test_fixtures_never_print_field_contents(self):
        for path in FIX.iterdir():
            if path.suffix not in {".py", ".qml", ".html"}:
                continue
            text = path.read_text()
            self.assertNotIn("GetText", text)
            self.assertNotIn(".get_text(", text)
            self.assertNotIn("echoMode: TextInput.Normal", text)

    def test_native_im_precedes_fallback_commit(self):
        bridge = (ROOT / "usr/share/mios/quickshell/OskBridge.qml").read_text()
        keys = (ROOT / "usr/share/mios/quickshell/VirtualKeyboard.qml").read_text()
        config = (ROOT / "usr/share/mios/quickshell/Config.qml").read_text()
        self.assertIn("readonly property bool fieldActive: active || fallbackActive", bridge)
        self.assertIn("if (active && keyboardVisible && local && !!targetAddress && typeof text === \"string\" && text.length > 0) send({ commit: text })", bridge)
        self.assertIn("&& available && active && !!targetAddress && !sensitive && !fallbackSensitive", bridge)
        self.assertIn("onVoiceBoundChanged: if (!voiceBound) cancelVoice()", bridge)
        self.assertIn("imBridge.active && !ctrlActive && !altActive && !superActive", keys)
        self.assertIn("physicalKeyboard: oskBridge.physicalKeyboard", config)
        presentation = (ROOT / "usr/share/mios/quickshell/OskPresentation.qml").read_text()
        self.assertIn("physicalKeyboard === false", presentation)
        self.assertIn("bridge.physicalKeyboard === false", bridge)

    def test_manual_controller_navigation_policy(self):
        config = (ROOT / "usr/share/mios/quickshell/Config.qml").read_text()
        rust = (ROOT / "tools/native/mios-inputd/src/osk.rs").read_text()
        self.assertIn("oskManualTarget !== targetAddress", config)
        self.assertIn("shellRoot.oskManual && shellRoot.oskManualTarget === targetAddress", config)
        self.assertIn("self.visible && self.local && ((self.im.available && self.im.active) || self.navigation)", rust)
        self.assertIn("routing.navigation = v && routing.visible", rust)

    def test_fallback_commit_requires_native_im(self):
        rust = (ROOT / "tools/native/mios-inputd/src/osk.rs").read_text()
        bridge = (ROOT / "usr/share/mios/quickshell/OskBridge.qml").read_text()
        self.assertIn("wl.im_state.available && wl.im_state.active && committable", rust)
        self.assertIn("function commit(text)", bridge)
        self.assertNotIn("fallbackActive && typeof text", bridge)

    def test_live_osk_check_is_read_only(self):
        if not INPUTD.is_file():
            self.skipTest("installed mios-inputd missing")
        env = os.environ.copy()
        env["XDG_RUNTIME_DIR"] = env.get("XDG_RUNTIME_DIR") or f"/run/user/{os.getuid()}"
        result = subprocess.run(
            [str(INPUTD), "osk", "check"],
            capture_output=True,
            text=True,
            timeout=5,
            env=env,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        data = json.loads(result.stdout)
        self.assertIn("physical_keyboard", data)
        self.assertIn("local_graphical", data)
        self.assertEqual(data.get("seat"), os.environ.get("XDG_SEAT", "seat0"))


class RuntimeIsolationTests(unittest.TestCase):
    def test_scrubs_live_session_and_accessibility_variables(self):
        import tempfile
        with tempfile.TemporaryDirectory(prefix="oskqa-isolation-", dir="/tmp") as raw:
            runtime = pathlib.Path(raw)
            os.chmod(runtime, 0o700)
            contaminated = {
                "HOME": "/home/live", "XDG_RUNTIME_DIR": "/run/user/1000",
                "DISPLAY": ":0", "WAYLAND_DISPLAY": "wayland-1",
                "HYPRLAND_INSTANCE_SIGNATURE": "live", "DBUS_SESSION_BUS_ADDRESS": "unix:path=/run/user/1000/bus",
                "AT_SPI_BUS_ADDRESS": "unix:path=/run/user/1000/at-spi/bus_0",
                "DBUS_STARTER_ADDRESS": "host", "DBUS_STARTER_BUS_TYPE": "session",
                "XDG_CONFIG_HOME": "/home/live/.config", "ATSPI_DBUS_IMPLEMENTATION": "dbus-broker",
            }
            env = oskqa.private_env(runtime, contaminated)
            for key in ("DISPLAY", "WAYLAND_DISPLAY", "HYPRLAND_INSTANCE_SIGNATURE",
                        "DBUS_SESSION_BUS_ADDRESS", "AT_SPI_BUS_ADDRESS",
                        "DBUS_STARTER_ADDRESS", "DBUS_STARTER_BUS_TYPE"):
                self.assertNotIn(key, env)
            self.assertEqual(env["XDG_RUNTIME_DIR"], str(runtime))
            self.assertEqual(env["ATSPI_DBUS_IMPLEMENTATION"], "dbus-daemon")
            self.assertEqual(env["GSETTINGS_BACKEND"], "memory")
            self.assertTrue(pathlib.Path(env["XDG_CONFIG_HOME"]).is_relative_to(runtime))
            self.assertEqual(contaminated["DISPLAY"], ":0")

    def test_rejects_foreign_runtime_before_spawn(self):
        import tempfile
        with tempfile.TemporaryDirectory(prefix="not-oskqa-", dir="/tmp") as raw:
            with self.assertRaises(RuntimeError):
                oskqa.require_private_runtime(raw)

    def test_private_bus_address_rejects_foreign_and_nonsocket_paths(self):
        import socket
        import tempfile
        with tempfile.TemporaryDirectory(prefix="oskqa-isolation-", dir="/tmp") as raw:
            runtime = pathlib.Path(raw)
            os.chmod(runtime, 0o700)
            path = runtime / "session-bus"
            with socket.socket(socket.AF_UNIX) as server:
                server.bind(str(path))
                self.assertEqual(oskqa.private_bus_address("unix:path=" + str(path), runtime),
                                 "unix:path=" + str(path))
                for addr in ("unix:path=/run/user/1000/at-spi/bus_0", "unix:abstract=host",
                             "unix:path=" + str(path) + ";unix:path=/run/user/1000/bus"):
                    with self.assertRaises((RuntimeError, OSError)):
                        oskqa.private_bus_address(addr, runtime)
            regular = runtime / "file"
            regular.write_text("fixture")
            with self.assertRaises(RuntimeError):
                oskqa.private_bus_address("unix:path=" + str(regular), runtime)


NESTED_MISSING = oskqa.nested_supported()


@unittest.skipUnless(not NESTED_MISSING, "nested compositor/AT-SPI stack missing: " + ", ".join(NESTED_MISSING))
class NestedMatrixTests(unittest.TestCase):
    session = None

    @classmethod
    def setUpClass(cls):
        cls.session = oskqa.NestedSession()
        try:
            cls.session.start()
        except Exception:
            cls.session.close()
            raise

    def setUp(self):
        self._apps = []

    def tearDown(self):
        for proc in getattr(self, "_apps", []):
            if proc.poll() is None:
                proc.terminate()
        time.sleep(0.2)

    def _launch(self, argv, extra_env=None):
        proc = self.session.launch(argv, extra_env=extra_env)
        self._apps.append(proc)
        return proc

    @classmethod
    def tearDownClass(cls):
        if cls.session:
            cls.session.close()

    def _helper_after_transition(self, app_name, password=False):
        helper = self.session.start_helper()
        self._apps.append(helper)
        time.sleep(0.3)
        before = self.session.helper_rows(helper)
        if not password:
            try:
                self.session.grab_editable(app_name, password=True)
            except AssertionError:
                pass
        self.session.grab_editable(app_name, password=password)
        after = before + self.session.helper_rows(helper, wait_s=1.2)
        helper.terminate()
        return after

    def test_qt_focused_editable_and_password_metadata(self):
        proc = self._launch([QML, str(FIX / "qt_fields.qml")])
        client = self.session.wait_client("mios-osk-qa-qt")
        self.assertFalse(client.get("xwayland"))
        app = self.session.find_app(name_substr="Qml")
        self.assertIsNotNone(_has(app, states=("EDITABLE",)), app)
        deadline = time.time() + 3
        focused = None
        while time.time() < deadline:
            app = self.session.find_app(name_substr="Qml")
            focused = _has(app, states=("FOCUSED", "EDITABLE"))
            if focused:
                break
            time.sleep(0.15)
        self.assertIsNotNone(focused, f"Qt editable field was not FOCUSED: {app}")
        self.assertIsNotNone(_has(app, role=23, states=("ACTIVE",)), f"Qt frame was not ACTIVE: {app}")
        password = _has(app, role=FOCUS.PASSWORD_TEXT, states=("EDITABLE",))
        self.assertIsNotNone(password, f"Qt password field missing PASSWORD_TEXT role: {app}")
        self.session.grab_editable("Qml", password=True)
        app = self.session.find_app(name_substr="Qml")
        self.assertIsNotNone(_has(app, role=FOCUS.PASSWORD_TEXT, states=("FOCUSED", "EDITABLE")), app)
        proc.terminate()

    def test_qt_helper_admits_after_focus_transition(self):
        proc = self._launch([QML, str(FIX / "qt_fields.qml")])
        self.session.wait_client("mios-osk-qa-qt")
        self.session.find_app(name_substr="Qml")
        rows = self._helper_after_transition("Qml", password=False)
        admitted = [r for r in rows if r["address"]]
        self.assertTrue(admitted, f"Qt focus transition was not admitted: {rows}")
        proc.terminate()

    def test_qt_password_sets_sensitive_without_reading_text(self):
        proc = self._launch([QML, str(FIX / "qt_fields.qml")])
        self.session.wait_client("mios-osk-qa-qt")
        self.session.find_app(name_substr="Qml")
        rows = self._helper_after_transition("Qml", password=True)
        sensitive = [r for r in rows if r["address"] and r["sensitive"] is True]
        self.assertTrue(sensitive, f"password focus did not set sensitive metadata: {rows}")
        proc.terminate()

    def test_qt_already_focused_field_is_admitted_when_helper_starts(self):
        proc = self._launch([QML, str(FIX / "qt_fields.qml")])
        self.session.wait_client("mios-osk-qa-qt")
        app = self.session.find_app(name_substr="Qml")
        self.assertIsNotNone(_has(app, states=("FOCUSED", "EDITABLE")), app)
        helper = self.session.start_helper()
        time.sleep(1.0)
        rows = self.session.helper_rows(helper)
        helper.terminate()
        admitted = [r for r in rows if r["address"]]
        self.assertTrue(
            admitted,
            "helper started after the Qt field was already focused and never admitted it: "
            + json.dumps(rows),
        )
        proc.terminate()

    def test_native_im_activates_for_qt_and_outranks_fallback(self):
        if not INPUTD.is_file():
            self.fail(f"mios-inputd missing: {INPUTD}")
        im = self.session.start_im(INPUTD)
        self._apps.append(im)
        proc = self._launch([QML, str(FIX / "qt_fields.qml")])
        self.session.wait_client("mios-osk-qa-qt")
        deadline = time.time() + 4
        states = []
        while time.time() < deadline:
            states.extend(self.session.im_states(im))
            if any(s.get("active") is True for s in states):
                break
            time.sleep(0.15)
        self.assertTrue(any(s.get("available") is True for s in states), states)
        self.assertTrue(
            any(s.get("active") is True for s in states),
            f"native text-input did not activate for Qt: {states}",
        )
        proc.terminate()
        im.terminate()

    def _assert_toolkit_focused_editable(self, title, app_name, xwayland=None):
        client = self.session.wait_client(title)
        if xwayland is not None:
            self.assertEqual(bool(client.get("xwayland")), xwayland, client)
        app = self.session.find_app(name_substr=app_name)
        self.assertIsNotNone(
            _has(app, states=("EDITABLE",)),
            f"{title} exposed no editable AT-SPI node: {app}",
        )
        focused = _has(app, states=("FOCUSED", "EDITABLE"))
        active = _has(app, role=23, states=("ACTIVE",)) or _has(app, role=16, states=("ACTIVE",)) or _has(
            app, role=69, states=("ACTIVE",)
        )
        self.assertIsNotNone(focused, f"{title} editable field is not FOCUSED: {app}")
        self.assertIsNotNone(active, f"{title} frame is not ACTIVE: {app}")
        return app

    def test_gtk3_wayland_focused_editable(self):
        proc = self._launch(
            ["python3", str(FIX / "gtk3_fields.py")],
            extra_env={"GDK_BACKEND": "wayland"},
        )
        self._assert_toolkit_focused_editable("mios-osk-qa-gtk3", "gtk3_fields", xwayland=False)
        proc.terminate()

    def test_gtk3_wayland_helper_admits_focus_transition(self):
        proc = self._launch(
            ["python3", str(FIX / "gtk3_fields.py")],
            extra_env={"GDK_BACKEND": "wayland"},
        )
        self.session.wait_client("mios-osk-qa-gtk3")
        self.session.find_app(name_substr="gtk3_fields")
        rows = self._helper_after_transition("gtk3_fields")
        admitted = [r for r in rows if r["address"]]
        self.assertTrue(admitted, f"GTK3 Wayland fallback did not admit a focused editable: {rows}")
        proc.terminate()

    def test_gtk4_wayland_focused_editable(self):
        proc = self._launch(["python3", str(FIX / "gtk4_fields.py")])
        self._assert_toolkit_focused_editable("mios-osk-qa-gtk4", "python3", xwayland=False)
        proc.terminate()

    def test_xwayland_gtk_focused_editable(self):
        if not self.session.x_display:
            self.fail("nested Hyprland did not publish an XWayland display")
        self.assertNotEqual(self.session.x_display, ":0")
        proc = self._launch(
            ["python3", str(FIX / "gtk3_fields.py")],
            extra_env={"GDK_BACKEND": "x11", "DISPLAY": self.session.x_display, "WAYLAND_DISPLAY": ""},
        )
        deadline = time.time() + 6
        client = None
        while time.time() < deadline:
            for item in self.session.clients():
                if item.get("title") == "mios-osk-qa-gtk3" and item.get("xwayland"):
                    client = item
                    break
            if client:
                break
            time.sleep(0.15)
        self.assertIsNotNone(client, "XWayland GTK client did not map")
        self._assert_toolkit_focused_editable("mios-osk-qa-gtk3", "gtk3_fields", xwayland=True)
        proc.terminate()

    def test_z_chromium_focused_editable(self):
        chrome = shutil.which("flatpak")
        if not chrome:
            self.fail("flatpak is required to launch the Chromium-class browser on this host")
        info = subprocess.run(
            ["flatpak", "info", "com.google.ChromeDev"],
            capture_output=True,
            text=True,
        )
        if info.returncode != 0:
            self.fail("Chrome Dev flatpak is not installed; Chromium/Electron matrix cell cannot run")
        profile = self.session.runtime / "chrome-profile"
        profile.mkdir()
        html = FIX / "chrome_fields.html"
        im = self.session.start_im(INPUTD)
        self._apps.append(im)
        proc = self._launch(
            [
                "flatpak",
                "run",
                f"--filesystem={self.session.runtime}",
                f"--filesystem={FIX}",
                "--socket=wayland",
                "--share=ipc",
                f"--env=WAYLAND_DISPLAY={self.session.env['WAYLAND_DISPLAY']}",
                f"--env=XDG_RUNTIME_DIR={self.session.runtime}",
                "com.google.ChromeDev",
                "--ozone-platform=wayland",
                "--enable-wayland-ime",
                "--wayland-text-input-version=3",
                f"--user-data-dir={profile}",
                "--no-first-run",
                "--force-renderer-accessibility",
                "--disable-gpu",
                "--password-store=basic",
                "--use-mock-keychain",
                "--class=mios-osk-qa-chrome",
                html.as_uri(),
            ]
        )
        client = self.session.wait_client("mios-osk-qa-chrome - Google Chrome", timeout=12)
        self.assertFalse(client["xwayland"])
        app = self.session.find_app(name_substr="Chrome", timeout=8)
        self.assertIsNotNone(_has(app, states=("EDITABLE",)), f"Chrome exposed no editable field: {app}")
        focused = _has(app, states=("FOCUSED", "EDITABLE"))
        self.assertIsNotNone(focused, f"Chrome editable field is not FOCUSED: {app}")
        # Exercise the native commit_string path in a Chromium rich editor.
        # The fixture transfers focus to a password field after the second event.
        states = self.session.im_states(im, wait_s=1)
        self.assertTrue(states and states[-1]["active"] and not states[-1]["sensitive"], states)
        generation = states[-1]["activation_generation"]
        for index, chunk in enumerate(("one", " two"), 1):
            self.assertEqual(self.session.activewindow().get("address"), client["address"])
            self.assertEqual(states[-1]["activation_generation"], generation)
            self.assertTrue(states[-1]["active"] and not states[-1]["sensitive"])
            os.write(self.session._im_hold, (json.dumps({"commit": chunk}) + "\n").encode())
            self.session.wait_client(f"mios-osk-qa-commits-{index} - Google Chrome")
            states.extend(self.session.im_states(im))
        self.assertNotEqual(states[-1]["activation_generation"], generation)
        self.assertTrue(states[-1]["sensitive"], states)
        proc.terminate()
        self.session._kill_runtime_processes()
        time.sleep(0.4)

    def test_electron_runtime_present(self):
        electron = shutil.which("electron") or shutil.which("electron-nightly")
        if not electron:
            self.fail("Electron is not installed; Chromium-class coverage is Chrome-only on this host")

    def test_terminal_focused_editable_or_manual_path(self):
        term = shutil.which("alacritty")
        if not term:
            self.fail("alacritty is required for the terminal matrix cell")
        proc = self._launch([term, "--title", "mios-osk-qa-term"])
        client = self.session.wait_client("mios-osk-qa-term")
        try:
            app = self.session.find_app(pid=client.get("pid"), timeout=4)
        except AssertionError:
            try:
                app = self.session.find_app(name_substr="Alacritty", timeout=2)
            except AssertionError as exc:
                self.fail(f"terminal did not register with AT-SPI, so fallback cannot see it: {exc}")
        focused = _has(app, states=("FOCUSED", "EDITABLE")) or _has(app, role=60, states=("FOCUSED",))
        self.assertIsNotNone(
            focused,
            f"terminal is not an AT-SPI focused editable; auto fallback cannot open and manual OSK is required: {app}",
        )
        proc.terminate()

    def test_gtk_native_im_activation(self):
        if not INPUTD.is_file():
            self.fail(f"mios-inputd missing: {INPUTD}")
        im = self.session.start_im(INPUTD)
        self._apps.append(im)
        proc = self._launch(
            ["python3", str(FIX / "gtk3_fields.py")],
            extra_env={"GDK_BACKEND": "wayland"},
        )
        self.session.wait_client("mios-osk-qa-gtk3")
        deadline = time.time() + 6
        states = []
        while time.time() < deadline:
            states.extend(self.session.im_states(im, wait_s=0.3))
            if any(s.get("active") is True for s in states):
                break
        self.assertTrue(
            any(s.get("active") is True for s in states),
            f"GTK3 Wayland did not activate native text-input: {states}",
        )
        proc.terminate()
        im.terminate()

    def test_nested_session_does_not_use_live_runtime(self):
        self.assertNotEqual(pathlib.Path(self.session.env["XDG_RUNTIME_DIR"]).resolve(), oskqa.LIVE_RUNTIME.resolve())
        self.assertTrue(str(self.session.runtime).startswith("/tmp/oskqalatest"))
        live_sock = oskqa.LIVE_RUNTIME / "mios/osk.sock"
        nested_sock = self.session.runtime / "mios/osk.sock"
        self.assertNotEqual(live_sock, nested_sock)


if __name__ == "__main__":
    unittest.main()
