#!/usr/bin/env python3
# AI-hint: End-to-end tests for the MiOS glass greeter WITHOUT touching the real greetd: a mock greetd socket
# (tests/greeter/mock_greetd.py), a private headless cage on its own XDG_RUNTIME_DIR/WAYLAND_DISPLAY, real
# key events through tests/greeter/vkbd.py, and a stub in place of tuigreet so every fallback path is
# observable (the stub records its PID: same PID as the launcher == the launcher exec'd it).
# Kills only the process groups it started. MIOS_GREETER_PREVIEW=<png> saves a screenshot of the greeter.
# Run inside a memory-capped scope:
#   systemd-run --user --scope -p MemoryMax=8G -p MemorySwapMax=0 python3 -I tests/test-greeter.py
# AI-related: usr/share/mios/greeter/, usr/libexec/mios/mios-greeter-session, tools/native/mios-gen/src/greeter.rs
import glob
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import tomllib
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.environ.get("MIOS_GREETER_ROOT", os.path.dirname(HERE))
GREETER = os.path.join(ROOT, "usr/share/mios/greeter")
LAUNCHER = os.path.join(ROOT, "usr/libexec/mios/mios-greeter-session")
MOCK = os.path.join(HERE, "greeter/mock_greetd.py")
VKBD = os.path.join(HERE, "greeter/vkbd.py")
SESSIONS = os.environ.get("MIOS_GREETER_REAL_SESSIONS", "/usr/share/wayland-sessions")
TUIGREET_ARGS = ["--time", "--asterisks", "--remember", "--remember-user-session",
                 "--sessions", "/usr/share/wayland-sessions:/usr/share/xsessions",
                 "--cmd", "/usr/local/bin/start-hyprland-igpu"]
HAVE_GUI = all(shutil.which(b) for b in ("cage", "qs", "grim"))
PASSWD = "mios:x:1000:1000:MiOS:/home/mios:/bin/bash\ndemo:x:1001:1001:Demo User:/home/demo:/bin/bash\n" \
         "svc:x:990:990:service:/:/usr/sbin/nologin\nnobody2:x:1002:1002::/:/sbin/nologin\n"


def wait_for(pred, timeout, step=0.1):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        v = pred()
        if v:
            return v
        time.sleep(step)
    return pred()


class Rig:
    """One mock greetd + one launcher run on a private runtime dir."""

    def __init__(self, tc, mock_args=("--user", "mios=hunter2"), launcher_args=(), env=None, sock=True):
        self.tc = tc
        self.tmp = tempfile.mkdtemp(prefix="mios-greeter-test-")
        # Wayland/IPC socket paths must stay under 108 bytes: keep the runtime dir short.
        self.rt = tempfile.mkdtemp(prefix="mgt-")
        os.chmod(self.rt, 0o700)
        self.transcript = os.path.join(self.tmp, "transcript.jsonl")
        self.stub_out = os.path.join(self.tmp, "stub.json")
        self.stub = os.path.join(self.tmp, "tuigreet-stub")
        with open(self.stub, "w") as f:
            f.write("#!/bin/sh\nprintf '{\"pid\": %s, \"argv\": \"%s\", \"sock\": \"%s\"}\\n' \"$$\" \"$*\" "
                    "\"${GREETD_SOCK:-}\" > " + self.stub_out + "\nexit 0\n")
        os.chmod(self.stub, 0o755)
        with open(os.path.join(self.tmp, "passwd"), "w") as f:
            f.write(PASSWD)
        self.sock = os.path.join(self.rt, "greetd.sock")
        self.mock = None
        if sock:
            self.mock = subprocess.Popen([sys.executable, "-I", MOCK, self.sock, self.transcript, *mock_args],
                                         start_new_session=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            tc.assertTrue(wait_for(lambda: os.path.exists(self.sock), 5), "mock greetd did not start")
        e = {k: v for k, v in os.environ.items()
             if k not in ("WAYLAND_DISPLAY", "DISPLAY", "HYPRLAND_INSTANCE_SIGNATURE", "GREETD_SOCK")}
        # The ordinary typed-key fixture models an attached physical
        # keyboard deterministically; controller tests explicitly replace
        # this public descriptor inventory. Never read actual input devices.
        keyboard_devices = os.path.join(self.tmp, "keyboard-devices")
        Path(keyboard_devices).write_text(
            'I: Bus=0003\nN: Name="Synthetic USB keyboard"\nB: KEY=53ff0000\n')
        e.update(XDG_RUNTIME_DIR=self.rt, WLR_BACKENDS="headless", WLR_LIBINPUT_NO_DEVICES="1",
                 MIOS_GREETER_TEST_DEVICES=keyboard_devices,
                 MIOS_GREETER_DRY_RUN="1", MIOS_GREETER_STATE=os.path.join(self.tmp, "state.json"),
                 MIOS_GREETER_PASSWD=os.path.join(self.tmp, "passwd"),
                 MIOS_GREETER_TUIGREET_CACHE=os.path.join(self.tmp, "no-tuigreet-cache"))
        if sock:
            e["GREETD_SOCK"] = self.sock
        e.update(env or {})
        args = list(launcher_args) or ["--greeter-dir", GREETER, "--sessions", SESSIONS,
                                       "--default-session", "hyprland", "--start-timeout", "20",
                                       "--heartbeat-timeout", "30"]
        self.log = open(os.path.join(self.tmp, "launcher.log"), "w+")
        self.proc = subprocess.Popen(["/bin/sh", LAUNCHER, *args, "--", "/bin/sh", self.stub, *TUIGREET_ARGS],
                                     env=e, start_new_session=True, stdout=self.log, stderr=subprocess.STDOUT)

    def status(self):
        for p in glob.glob(os.path.join(self.rt, "mios-greeter.*/status")):
            try:
                with open(p) as f:
                    return f.read().strip()
            except OSError:
                pass
        return ""

    def wait_ready(self):
        self.tc.assertTrue(wait_for(lambda: self.status() == "ready", 25), "greeter never became ready:\n" + self.output())
        time.sleep(0.6)  # first frame + initial focus

    def keys(self, *steps, allow_close=False):
        r = subprocess.run([sys.executable, "-I", VKBD, *(["--allow-close"] if allow_close else []), "sleep:300", *steps], timeout=60, capture_output=True, text=True,
                           env={**os.environ, "XDG_RUNTIME_DIR": self.rt, "WAYLAND_DISPLAY": "wayland-0"})
        self.tc.assertEqual(r.returncode, 0, r.stderr)
        time.sleep(0.4)

    def shot(self, path):
        r = subprocess.run(["grim", path], timeout=20, capture_output=True, text=True,
                           env={**os.environ, "XDG_RUNTIME_DIR": self.rt, "WAYLAND_DISPLAY": "wayland-0"})
        self.tc.assertEqual(r.returncode, 0, r.stderr)

    def transcript_msgs(self, direction="in"):
        if not os.path.exists(self.transcript):
            return []
        with open(self.transcript) as f:
            rows = [json.loads(line) for line in f if line.strip()]
        return [row["msg"] for row in rows if row["dir"] == direction]

    def stub_result(self):
        try:
            with open(self.stub_out) as f:
                return json.load(f)
        except (OSError, ValueError):
            return None

    def output(self):
        self.log.flush()
        self.log.seek(0)
        return self.log.read()

    def wait_exit(self, timeout):
        try:
            return self.proc.wait(timeout)
        except subprocess.TimeoutExpired:
            return None

    def close(self):
        for p in (self.proc, self.mock):
            if p is None:
                continue
            try:
                os.killpg(p.pid, signal.SIGKILL)  # only the groups this rig started
            except ProcessLookupError:
                pass
            try:
                p.wait(5)
            except subprocess.TimeoutExpired:
                pass
        self.log.close()
        shutil.rmtree(self.rt, ignore_errors=True)
        if not os.environ.get("MIOS_GREETER_KEEP"):
            shutil.rmtree(self.tmp, ignore_errors=True)


class Lint(unittest.TestCase):
    LINT = shutil.which("qmllint") or shutil.which("qmllint-qt6") or "/usr/lib64/qt6/bin/qmllint"

    def test_login_dock_shares_layout_without_desktop_services(self):
        shell = (Path(GREETER) / "shell.qml").read_text(encoding="utf-8")
        keyboard = (Path(GREETER) / "LoginKeyboard.qml").read_text(encoding="utf-8")
        button = (Path(GREETER) / "GlassButton.qml").read_text(encoding="utf-8")
        self.assertEqual(os.readlink(os.path.join(GREETER, "KeyboardLayout.qml")),
                         "../quickshell/KeyboardLayout.qml")
        self.assertIn("id: loginDock", shell)
        self.assertIn("color: Glass.fill", shell)
        self.assertIn("barHeight: shell.theme.dockHeight", shell)
        self.assertIn("anchors.bottom: buttons.top", shell)
        self.assertIn("available: loginDock.y", shell)
        self.assertIn("iconActive: keyboard.expanded", shell)
        self.assertIn("button.iconActive ? button.theme.cursor", button)
        self.assertIn("case Qt.Key_F4: keyboard.toggle()", shell)
        self.assertIn("loginOnly: true", keyboard)
        self.assertIn("if (expanded) home()", keyboard)
        self.assertIn("navActive: controllerFocusMode && activeFocus", keyboard)
        self.assertIn("keyboard.enterFocus(false)", shell)
        shared = (Path(GREETER) / "KeyboardLayout.qml").read_text(encoding="utf-8")
        self.assertIn('if (navActive) navigate("left")', shared)
        self.assertIn("activateFocused()", shared)
        self.assertIn("field.input", keyboard)
        self.assertNotIn("VirtualKeyboard {", shell)
        for forbidden in ("OskBridge", "DockLamp", "Quickshell.Hyprland",
                          "mios-osk-send"):
            self.assertNotIn(forbidden, shell + keyboard)

    def test_qmllint_greeter(self):
        if not os.access(self.LINT, os.X_OK):
            self.skipTest("qmllint missing")
        files = sorted(f for f in os.listdir(GREETER) if f.endswith(".qml"))
        self.assertIn("shell.qml", files)
        # Keep shared types in the greeter module when qmllint canonicalizes symlink
        # targets. Absolute filenames identify each input within that module.
        with tempfile.TemporaryDirectory() as tmp:
            module_dir = Path(tmp).resolve() / "MiOS" / "Greeter"
            shutil.copytree(GREETER, module_dir, symlinks=False)
            out = subprocess.run([self.LINT, "-I", "/usr/lib64/qt6/qml",
                                  *(str(module_dir / f) for f in files)], cwd=module_dir,
                                 capture_output=True, text=True, timeout=120)
        text = out.stdout + out.stderr
        self.assertEqual(out.returncode, 0, text)
        self.assertNotIn("[syntax]", text)
        self.assertNotIn("Error:", text)
        warnings = [l for l in text.splitlines() if l.startswith("Warning:")]
        self.assertEqual(warnings, [], "\n".join(warnings))

    def test_negative_qmllint_catches_broken_greeter(self):
        if not os.access(self.LINT, os.X_OK):
            self.skipTest("qmllint missing")
        with tempfile.TemporaryDirectory() as d:
            with open(os.path.join(GREETER, "shell.qml")) as f:
                src = f.read()
            with open(os.path.join(d, "shell.qml"), "w") as f:
                f.write(src.replace("function submit() {", "function submit( {", 1))
            out = subprocess.run([self.LINT, "shell.qml"], cwd=d, capture_output=True, text=True, timeout=60)
            # Qt 6.8 reports the location and expected token without a category.
            text = out.stdout + out.stderr
            self.assertNotEqual(out.returncode, 0, text)
            self.assertRegex(text, r"\[syntax\]|shell\.qml:\d+:\d+: Expected token")

    def test_hyprland_provisions_the_configured_login_stack(self):
        with open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb") as fh:
            data = tomllib.load(fh)
        packages = set(data["packages"]["hyprland"]["pkgs"])
        self.assertTrue({"greetd", "cage", "tuigreet"} <= packages)

    def test_theme_is_the_shared_projection(self):
        self.assertEqual(os.readlink(os.path.join(GREETER, "Theme.qml")), "../quickshell/Theme.qml")

    def test_launcher_is_posix_sh(self):
        self.assertEqual(subprocess.run(["sh", "-n", LAUNCHER]).returncode, 0)
        if shutil.which("shellcheck"):
            r = subprocess.run(["shellcheck", "-s", "sh", LAUNCHER], capture_output=True, text=True)
            self.assertEqual(r.returncode, 0, r.stdout)


@unittest.skipUnless(HAVE_GUI, "cage/qs/grim missing")
class Glass(unittest.TestCase):
    def rig(self, **kw):
        r = Rig(self, **kw)
        self.addCleanup(r.close)
        return r

    def test_boot_gpu_overrides_stale_glass_session_memory(self):
        for profile, selected, stale in (
            ("igpu", "hyprland", "mios-desktop-dgpu"),
            ("dgpu", "mios-desktop-dgpu", "hyprland"),
        ):
            with self.subTest(profile=profile), tempfile.TemporaryDirectory(prefix="mios-gpu-greeter-") as work:
                for name in ("hyprland", "mios-desktop-dgpu"):
                    shutil.copy(os.path.join(ROOT, "usr/share/wayland-sessions", name + ".desktop"), work)
                state = os.path.join(work, "state.json")
                with open(state, "w") as stream:
                    json.dump({"session": stale}, stream)
                r = self.rig(env={"MIOS_GREETER_STATE": state, "MIOS_GREETER_BOOT_SESSION": selected},
                             launcher_args=("--greeter-dir", GREETER, "--sessions", work,
                                            "--default-session", selected))
                r.wait_ready()
                r.keys("key:Down", "key:Tab", "text:hunter2", "key:Enter", allow_close=True)
                self.assertEqual(r.wait_exit(20), 0, r.output())
                start = [m for m in r.transcript_msgs() if m.get("type") == "start_session"]
                self.assertEqual(len(start), 1)
                self.assertEqual(start[0]["cmd"], ["/usr/bin/mios-gen", "hyprland-session",
                                                   "--hardware-profile", profile])

    def test_login_wrong_then_right_password_launches_hyprland_without_fallback(self):
        r = self.rig()
        r.wait_ready()
        preview = os.environ.get("MIOS_GREETER_PREVIEW")
        r.keys("key:Down", "key:Tab")          # Up/Down picks a user from passwd (mios first; svc/nologin hidden)
        if preview:
            r.keys("text:hunter")               # show a half-typed password in the preview
            r.shot(preview)
            r.keys(*["key:BackSpace"] * 6)
        r.keys("text:wrongpw", "key:Enter")
        self.assertTrue(wait_for(lambda: any(m.get("type") == "cancel_session" for m in r.transcript_msgs()), 10))
        r.shot(os.path.join(r.tmp, "error.png"))
        msgs = r.transcript_msgs()
        self.assertEqual(msgs[0], {"type": "create_session", "username": "mios"})
        self.assertEqual(msgs[1]["response"], "wrongpw")
        self.assertEqual(r.status(), "ready", "auth failure must not end the greeter")
        if preview:
            shutil.copy(os.path.join(r.tmp, "error.png"), preview.replace(".png", "-error.png"))
        # Focus returned to the cleared password field: just type and press Enter.
        r.keys("text:hunter2", "key:Enter", allow_close=True)
        self.assertEqual(r.wait_exit(20), 0, r.output())
        start = [m for m in r.transcript_msgs() if m.get("type") == "start_session"]
        self.assertEqual(len(start), 1)
        # hyprland.desktop is projected from [desktop.hyprland.hardware_profiles.igpu]: it names its profile.
        self.assertEqual(start[0]["cmd"], ["/usr/bin/mios-gen", "hyprland-session", "--hardware-profile", "igpu"])
        self.assertIn("XDG_SESSION_TYPE=wayland", start[0]["env"])
        self.assertIn("XDG_CURRENT_DESKTOP=Hyprland", start[0]["env"])
        self.assertIsNone(r.stub_result(), "fallback must NOT run after a successful login")
        with open(os.path.join(r.tmp, "state.json")) as f:
            self.assertEqual(json.load(f), {"user": "mios", "session": "hyprland"})

    def test_session_choice_terminal_console_and_extra_pam_prompt(self):
        sess = tempfile.mkdtemp(prefix="mios-greeter-sessions-")
        self.addCleanup(shutil.rmtree, sess, True)
        for f in ("hyprland.desktop", "tmux-console.desktop"):
            shutil.copy(os.path.join(SESSIONS, f), sess)
        r = self.rig(mock_args=("--user", "demo=pw1", "--otp", "demo=424242", "--info", "demo=Welcome back"),
                     launcher_args=("--greeter-dir", GREETER, "--sessions", sess, "--default-session", "hyprland"))
        r.wait_ready()
        r.keys("key:Down", "key:Down", "key:Tab", "text:pw1", "key:F2", "key:Enter")
        self.assertTrue(wait_for(lambda: len(r.transcript_msgs()) >= 2, 10), r.transcript_msgs())
        r.keys("sleep:300", "text:424242", "key:Enter", allow_close=True)
        self.assertEqual(r.wait_exit(20), 0, r.output())
        start = [m for m in r.transcript_msgs() if m.get("type") == "start_session"]
        self.assertEqual(start[0]["cmd"], ["/usr/libexec/mios/mios-terminal"], start)
        self.assertIsNone(r.stub_result())

    def test_login_dock_reveal_does_not_start_authentication(self):
        # No physical keyboard is present in this isolated fixture. Capture
        # the dock before any credentials have been entered.
        r = self.rig(env={"MIOS_GREETER_TEST_DEVICES": "/nonexistent-greeter-test-devices"})
        r.wait_ready()
        preview = os.environ.get("MIOS_GREETER_DOCK_PREVIEW_DIR") or r.tmp
        r.shot(os.path.join(preview, "dock-open.png"))
        r.keys("key:F4")
        r.shot(os.path.join(preview, "dock-closed.png"))
        r.keys("key:F4")
        r.shot(os.path.join(preview, "dock-reopened.png"))
        self.assertEqual(r.status(), "ready")
        self.assertFalse(any(m.get("type") == "create_session" for m in r.transcript_msgs()))
        self.assertIsNone(r.stub_result())

    def test_controller_dpad_initial_grid_login(self):
        self._controller_dpad_login(check_inputd=False)

    def test_controller_dpad_initial_grid_username_and_password(self):
        self._controller_dpad_login(check_inputd=False, remembered=False)

    def test_controller_dpad_osk_login_and_greeter_inputd(self):
        self._controller_dpad_login(check_inputd=True)

    def _controller_dpad_login(self, check_inputd, remembered=True):
        # Exact wide-mode row geometry from KeyboardLayout.qml
        rows = [
            [("Esc", 1.18), ("Tab", 1.16), ("Left", 0.9), ("Up", 0.9), ("Down", 0.9), ("Right", 0.9)],
            [("`", 1.0), ("1", 1.0), ("2", 1.0), ("3", 1.0), ("4", 1.0), ("5", 1.0),
             ("6", 1.0), ("7", 1.0), ("8", 1.0), ("9", 1.0), ("0", 1.0), ("-", 1.0), ("=", 1.0), ("BS", 1.5)],
            [("q", 1.0), ("w", 1.0), ("e", 1.0), ("r", 1.0), ("t", 1.0),
             ("y", 1.0), ("u", 1.0), ("i", 1.0), ("o", 1.0), ("p", 1.0), ("[", 1.0), ("]", 1.0), ("\\", 1.0)],
            [("Caps", 1.3), ("a", 1.0), ("s", 1.0), ("d", 1.0), ("f", 1.0), ("g", 1.0),
             ("h", 1.0), ("j", 1.0), ("k", 1.0), ("l", 1.0), (";", 0.9), ("'", 0.9), ("Return", 1.6)],
            [("Shift", 1.6), ("z", 1.0), ("x", 1.0), ("c", 1.0), ("v", 1.0), ("b", 1.0),
             ("n", 1.0), ("m", 1.0), (",", 1.0), (".", 1.0), ("/", 1.0)],
            [("?123", 1.5), ("Space", 4.5)],
        ]

        def centers(row_idx):
            total = sum(frac for _, frac in rows[row_idx])
            cur = 0.0
            out = []
            for name, frac in rows[row_idx]:
                out.append((name, (cur + frac / 2.0) / total))
                cur += frac
            return out

        def move_to(state, target_row, target_label):
            row, col = state
            keys = []
            while row != target_row:
                step = 1 if target_row > row else -1
                cur_cx = centers(row)[col][1]
                next_row = row + step
                nc_list = centers(next_row)
                col = min(range(len(nc_list)), key=lambda i: abs(nc_list[i][1] - cur_cx))
                row = next_row
                keys.append("key:Down" if step > 0 else "key:Up")
            target_col = [lbl for lbl, _ in rows[row]].index(target_label)
            while col != target_col:
                if target_col > col:
                    col += 1
                    keys.append("key:Right")
                else:
                    col -= 1
                    keys.append("key:Left")
            return (row, col), keys

        work = tempfile.mkdtemp(prefix="mios-greeter-dpad-")
        self.addCleanup(shutil.rmtree, work, True)
        devices = os.path.join(work, "devices")
        with open(devices, "w") as f:
            f.write('I: Bus=0006\nN: Name="mios-vctl-keyboard"\nB: KEY=ffffffffffffffff\n\n'
                    'I: Bus=0005\nN: Name="DualSense Wireless Controller Touchpad"\nB: KEY=2420 10000 0 0 0 0\n')
        # The saved synthetic account is selected on the real mock greeter
        # startup. With no physical keyboard the shared navActive grid must
        # already highlight q, so the D-pad works without preparatory Tab
        # or Down presses.
        state_path = os.path.join(work, "remembered.json")
        Path(state_path).write_text(json.dumps({"user": "mios", "session": "hyprland"}))
        env = {"MIOS_GREETER_TEST_DEVICES": devices}
        if remembered:
            env["MIOS_GREETER_STATE"] = state_path
        inputd_log = os.path.join(work, "inputd.log")
        if check_inputd:
            inputd_stub = os.path.join(work, "inputd-stub")
            with open(inputd_stub, "w") as f:
                f.write(f"#!/bin/sh\ntrap 'echo stopped >> {inputd_log}; exit 0' TERM INT\n"
                        f"echo \"started $*\" >> {inputd_log}\nwhile :; do sleep 0.2; done\n")
            os.chmod(inputd_stub, 0o755)
            env["MIOS_GREETER_INPUTD"] = inputd_stub

        r = self.rig(env=env)
        r.wait_ready()
        if check_inputd:
            # Also prove reopening preserves the controller-ready state.
            r.keys("key:F4", "sleep:200", "key:F4")
        self.assertFalse(any(m.get("type") == "create_session" for m in r.transcript_msgs()))
        if not remembered:
            state = (2, 0)
            seq = []
            for target in [(4, "m"), (2, "i"), (2, "o"), (3, "s"), (3, "Return")]:
                state, moves = move_to(state, *target)
                seq.extend(moves)
                seq.extend(["key:Enter", "sleep:80"])
            r.keys(*seq)
            # Username Return selects password locally, not a PAM attempt.
            self.assertFalse(any(m.get("type") == "create_session" for m in r.transcript_msgs()))
        # Type "hunter2" and submit using only D-pad arrow keys + Enter on the OSK.
        state = (2, 0)
        seq = []
        for target in [(3, "h"), (2, "u"), (4, "n"), (2, "t"), (2, "e"), (2, "r"), (1, "2"), (3, "Return")]:
            state, moves = move_to(state, *target)
            seq.extend(moves)
            seq.append("key:Enter")
            seq.append("sleep:80")
        r.keys(*seq, allow_close=True)
        self.assertEqual(r.wait_exit(20), 0, r.output())
        self.assertIsNone(r.stub_result(), "fallback must NOT run after a successful D-pad OSK login")
        msgs = r.transcript_msgs()
        starts = [m for m in msgs if m.get("type") == "start_session"]
        self.assertEqual(len(starts), 1, msgs)
        pw_msgs = [m.get("response") for m in msgs if m.get("type") == "post_auth_message_response"]
        self.assertEqual(pw_msgs, ["hunter2"], msgs)
        self.assertNotIn("hunter2", r.output(), "mock secret must not appear in launcher log")
        if check_inputd:
            with open(inputd_log) as f:
                inputd_text = f.read()
            self.assertIn("started serve --greeter", inputd_text)
            self.assertIn("stopped", inputd_text)

    def test_power_actions_need_confirmation(self):
        marks = tempfile.mkdtemp(prefix="mios-greeter-power-")
        self.addCleanup(shutil.rmtree, marks, True)
        r = self.rig(env={"MIOS_GREETER_POWEROFF_CMD": "touch " + os.path.join(marks, "poweroff"),
                          "MIOS_GREETER_REBOOT_CMD": "touch " + os.path.join(marks, "reboot")})
        r.wait_ready()
        r.keys("key:F12")
        time.sleep(0.5)
        self.assertFalse(os.path.exists(os.path.join(marks, "poweroff")), "one F12 must only ask")
        r.keys("key:F12")
        self.assertTrue(wait_for(lambda: os.path.exists(os.path.join(marks, "poweroff")), 5), r.output())
        r.keys("key:F11", "key:Escape", "key:F11")
        time.sleep(0.5)
        self.assertFalse(os.path.exists(os.path.join(marks, "reboot")), "Esc must cancel a pending reboot")
        r.keys("key:F11")
        self.assertTrue(wait_for(lambda: os.path.exists(os.path.join(marks, "reboot")), 5))

    def test_negative_test_mode_never_runs_default_power_commands(self):
        r = self.rig()  # dry run, no explicit commands: F12 twice must only print
        r.wait_ready()
        r.keys("key:F12", "key:F12")
        time.sleep(0.5)
        self.assertIsNone(r.proc.poll(), "greeter still up, host untouched")

    # ---- fallback paths: the launcher must exec tuigreet (same PID) ----------------------------
    def assert_fell_back(self, r, why, timeout=30):
        self.assertEqual(r.wait_exit(timeout), 0, r.output())
        res = r.stub_result()
        self.assertIsNotNone(res, "tuigreet stub never ran:\n" + r.output())
        self.assertEqual(res["pid"], r.proc.pid, "launcher must exec the fallback, not fork it")
        self.assertEqual(res["argv"], " ".join(TUIGREET_ARGS))
        self.assertIn(why, r.output())

    def test_fallback_operator_text_login_f10(self):
        r = self.rig()
        r.wait_ready()
        r.keys("key:F10", allow_close=True)
        self.assert_fell_back(r, "operator chose text login")
        self.assertEqual(r.stub_result()["sock"], r.sock, "tuigreet must inherit GREETD_SOCK")

    def test_fallback_when_greeter_crashes_at_start(self):
        r = self.rig(env={"MIOS_GREETER_QS": "/bin/false"})
        self.assert_fell_back(r, "without launching a session")

    def test_fallback_when_greeter_killed_after_ready(self):
        r = self.rig()
        r.wait_ready()
        out = subprocess.run(["pgrep", "-g", str(r.proc.pid), "-x", "qs|quickshell"], capture_output=True, text=True)
        pids = [int(p) for p in out.stdout.split()]
        self.assertTrue(pids, "qs not found in the rig's process group")
        for p in pids:
            os.kill(p, signal.SIGKILL)
        self.assert_fell_back(r, "without launching a session")

    def test_fallback_when_greeter_never_ready(self):
        hang = os.path.join(tempfile.mkdtemp(prefix="mios-greeter-hang-"), "qs")
        self.addCleanup(shutil.rmtree, os.path.dirname(hang), True)
        with open(hang, "w") as f:
            f.write("#!/bin/sh\nexec sleep 600\n")
        os.chmod(hang, 0o755)
        r = self.rig(env={"MIOS_GREETER_QS": hang},
                     launcher_args=("--greeter-dir", GREETER, "--sessions", SESSIONS, "--start-timeout", "3"))
        t0 = time.monotonic()
        self.assert_fell_back(r, "not ready within 3s")
        self.assertLess(time.monotonic() - t0, 15)

    def test_fallback_when_greeter_hangs_after_ready(self):
        r = self.rig(launcher_args=("--greeter-dir", GREETER, "--sessions", SESSIONS, "--heartbeat-timeout", "7"))
        r.wait_ready()
        out = subprocess.run(["pgrep", "-g", str(r.proc.pid), "-x", "qs|quickshell"], capture_output=True, text=True)
        stopped = [int(p) for p in out.stdout.split()]
        self.assertTrue(stopped)
        for p in stopped:
            os.kill(p, signal.SIGSTOP)
        self.assert_fell_back(r, "no heartbeat", timeout=30)
        time.sleep(0.5)
        self.assertFalse([p for p in stopped if os.path.exists(f"/proc/{p}") and
                          open(f"/proc/{p}/stat").read().split()[2] != "Z"],
                         "the hung greeter must be killed, not left behind")

    def test_fallback_without_greetd_socket(self):
        r = self.rig(sock=False)
        self.assert_fell_back(r, "GREETD_SOCK not a socket")

    def test_fallback_when_compositor_missing(self):
        r = self.rig(env={"MIOS_GREETER_CAGE": "/nonexistent/cage"})
        self.assert_fell_back(r, "compositor /nonexistent/cage missing")

    def test_negative_control_healthy_greeter_does_not_fall_back(self):
        r = self.rig()
        r.wait_ready()
        status, = glob.glob(os.path.join(r.rt, "mios-greeter.*/status"))
        first = os.stat(status).st_mtime_ns
        self.assertTrue(wait_for(lambda: os.stat(status).st_mtime_ns > first, 9),
                        "greeter did not refresh its heartbeat")
        self.assertEqual(r.status(), "ready")
        self.assertIsNone(r.proc.poll(), r.output())
        self.assertIsNone(r.stub_result())


if __name__ == "__main__":
    unittest.main(verbosity=2)
