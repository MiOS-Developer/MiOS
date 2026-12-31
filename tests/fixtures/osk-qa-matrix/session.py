#!/usr/bin/env python3
"""Private nested compositor + AT-SPI session for OSK QA.

Never attaches to the live desktop bus, never reads field text, never
creates host uinput devices, and never talks to the live inputd socket.
"""
from __future__ import annotations

import importlib.util
import json
import os
import pathlib
import shutil
import signal
import socket
import stat
import sys
import subprocess
import tempfile
import time
from urllib.parse import unquote

ROOT = pathlib.Path(__file__).resolve().parents[3]
HELPER = ["bash", str(ROOT / "tools/lib/miosd.sh"), "mios-osk-focus.py"]
LIVE_RUNTIME = pathlib.Path("/run/user") / str(os.getuid())


def _which(*names):
    for name in names:
        path = shutil.which(name)
        if path:
            return path
    return None


def nested_supported():
    missing = []
    for label, names in (
        ("dbus-daemon", ("dbus-daemon",)),
        ("Hyprland", ("Hyprland",)),
        ("mutter", ("mutter",)),
        ("at-spi-bus-launcher", ("/usr/libexec/at-spi-bus-launcher",)),
        ("at-spi2-registryd", ("/usr/libexec/at-spi2-registryd",)),
    ):
        if names[0].startswith("/"):
            if not pathlib.Path(names[0]).is_file():
                missing.append(label)
        elif not _which(*names):
            missing.append(label)
    # Never import GI/AT-SPI in the long-lived parent before isolation.
    if importlib.util.find_spec("gi") is None:
        missing.append("Atspi")
    return missing


def require_private_runtime(runtime):
    root = pathlib.Path(runtime).resolve(strict=True)
    st = root.stat()
    if (root == LIVE_RUNTIME.resolve() or root.parent != pathlib.Path("/tmp")
            or not root.name.startswith("oskqa") or st.st_uid != os.getuid()
            or not stat.S_ISDIR(st.st_mode) or stat.S_IMODE(st.st_mode) != 0o700):
        raise RuntimeError("refusing non-private QA runtime")
    return root


def private_env(runtime, source):
    runtime = require_private_runtime(runtime)
    env = dict(source)
    for key in ("DISPLAY", "WAYLAND_DISPLAY", "HYPRLAND_INSTANCE_SIGNATURE",
                "DBUS_SESSION_BUS_ADDRESS", "DBUS_SESSION_BUS_PID",
                "DBUS_STARTER_ADDRESS", "DBUS_STARTER_BUS_TYPE",
                "AT_SPI_BUS_ADDRESS", "SESSION_MANAGER", "DESKTOP_AUTOSTART_ID",
                "XAUTHORITY", "XDG_SESSION_ID"):
        env.pop(key, None)
    env.update({
        "HOME": str(runtime / "home"), "XDG_RUNTIME_DIR": str(runtime),
        "XDG_CONFIG_HOME": str(runtime / "config"), "XDG_CACHE_HOME": str(runtime / "cache"),
        "XDG_DATA_HOME": str(runtime / "data"), "XDG_STATE_HOME": str(runtime / "state"),
        "GSETTINGS_BACKEND": "memory",
        # Upstream broker unlinks its target pathname before bind; use a
        # standalone daemon for a QA session which is not a systemd user unit.
        "ATSPI_DBUS_IMPLEMENTATION": "dbus-daemon",
        "NO_AT_BRIDGE": "0", "GTK_A11Y": "atspi",
        "QT_ACCESSIBILITY": "1", "QT_LINUX_ACCESSIBILITY_ALWAYS_ON": "1",
        "QT_QPA_PLATFORM": "wayland",
    })
    return env


def private_bus_address(address, runtime):
    runtime = require_private_runtime(runtime)
    if not address.startswith("unix:path=") or ";" in address:
        raise RuntimeError("QA bus must use a private filesystem socket")
    path = pathlib.Path(unquote(address.split(",", 1)[0][len("unix:path="):]))
    if not path.is_absolute() or path.parent.resolve(strict=True) not in (runtime, runtime / "at-spi"):
        raise RuntimeError("QA bus escaped private runtime")
    st = path.lstat()
    if not stat.S_ISSOCK(st.st_mode) or st.st_uid != os.getuid():
        raise RuntimeError("QA bus is not an owned socket")
    return address


def live_a11y_fingerprint():
    # Metadata only: any change during a QA session fails the isolation gate.
    try:
        return sorted((p.name, st.st_ino, st.st_ctime_ns)
                      for p in (LIVE_RUNTIME / "at-spi").iterdir()
                      if stat.S_ISSOCK((st := p.lstat()).st_mode))
    except FileNotFoundError:
        return []



class NestedSession:
    def __init__(self):
        self.runtime = pathlib.Path(tempfile.mkdtemp(prefix="oskqalatest", dir="/tmp"))
        os.chmod(self.runtime, 0o700)
        self.procs = []
        self.env = None
        self.x_display = None
        self.signature = None
        self._dbus_pid = None
        self._im_hold = None
        self.mutter_display = "wayland-" + self.runtime.name

    def start(self):
        missing = nested_supported()
        if missing:
            raise RuntimeError("nested OSK QA dependencies missing: " + ", ".join(missing))
        try:
            return self._start()
        except Exception:
            self.close()
            raise

    def _start(self):
        hypr = self.runtime / "hyprconf"
        hypr.mkdir()
        (hypr / "hyprland.conf").write_text(
            "monitor = , 1024x768@60, 0x0, 1\n"
            "misc { disable_hyprland_logo = true; disable_splash_rendering = true; force_default_wallpaper = 0 }\n"
            "xwayland { enabled = true }\n"
        )
        self.env = private_env(self.runtime, os.environ)
        pathlib.Path(self.env["HOME"]).mkdir()
        self._live_a11y_before = live_a11y_fingerprint()
        session_path = self.runtime / "session-bus"
        session_addr = "unix:path=" + str(session_path)
        # No dbus-launch with the host DISPLAY, no implicit session activation.
        self._spawn(["dbus-daemon", "--session", "--nofork", "--nopidfile",
                     "--address=" + session_addr], env=self.env)
        self._wait(session_path.is_socket, 4, "private session bus")
        self.env["DBUS_SESSION_BUS_ADDRESS"] = private_bus_address(session_addr, self.runtime)
        before_x = self._x_sockets()
        self._spawn(["/usr/libexec/at-spi-bus-launcher", "--launch-immediately"])
        self._wait(lambda: self._a11y_ready(), 4, "AT-SPI bus")
        self._assert_live_a11y_unchanged()
        self._spawn(["/usr/libexec/at-spi2-registryd"])
        self._enable_a11y()
        self._spawn(
            [
                "mutter",
                "--wayland",
                "--headless",
                "--no-x11",
                "--virtual-monitor",
                "1024x768",
                "--wayland-display",
                self.mutter_display,
            ]
        )
        self._wait(lambda: (self.runtime / self.mutter_display).exists(), 5, "mutter wayland socket")
        hypr_env = dict(self.env, WAYLAND_DISPLAY=self.mutter_display)
        self._spawn(["Hyprland", "-c", str(hypr / "hyprland.conf")], env=hypr_env)
        self._wait(self._hypr_ready, 8, "nested Hyprland")
        self.env["WAYLAND_DISPLAY"] = "wayland-1"
        self.env["HYPRLAND_INSTANCE_SIGNATURE"] = self.signature
        after_x = self._x_sockets()
        new = sorted(s for s in after_x - before_x if not s.endswith("_"))
        if new:
            self.x_display = ":" + new[0][1:]
        self._assert_live_a11y_unchanged()
        return self

    def close(self):
        if self._im_hold:
            try:
                os.close(self._im_hold)
            except OSError:
                pass
            self._im_hold = None
        for proc in reversed(self.procs):
            if proc.poll() is None:
                proc.send_signal(signal.SIGTERM)
        deadline = time.time() + 3
        for proc in reversed(self.procs):
            remaining = max(0.1, deadline - time.time())
            try:
                proc.wait(timeout=remaining)
            except subprocess.TimeoutExpired:
                proc.kill()
        if self._dbus_pid:
            try:
                os.kill(self._dbus_pid, signal.SIGTERM)
            except OSError:
                pass
        self._kill_runtime_processes()
        shutil.rmtree(self.runtime, ignore_errors=True)
        if hasattr(self, "_live_a11y_before"):
            self._assert_live_a11y_unchanged()

    def _kill_runtime_processes(self):
        runtime = str(self.runtime)
        pids = []
        for entry in pathlib.Path("/proc").iterdir():
            if not entry.name.isdigit():
                continue
            pid = int(entry.name)
            if pid in (os.getpid(), os.getppid()):
                continue
            try:
                env = (entry / "environ").read_bytes().replace(b"\x00", b"\n").decode("utf-8", "replace")
            except OSError:
                continue
            if f"XDG_RUNTIME_DIR={runtime}" in env.splitlines():
                pids.append(pid)
        for pid in pids:
            try:
                os.kill(pid, signal.SIGTERM)
            except OSError:
                pass
        deadline = time.time() + 2
        while time.time() < deadline and pids:
            alive = []
            for pid in pids:
                try:
                    os.kill(pid, 0)
                except OSError:
                    continue
                alive.append(pid)
            pids = alive
            if pids:
                time.sleep(0.1)
        for pid in pids:
            try:
                os.kill(pid, signal.SIGKILL)
            except OSError:
                pass

    def launch(self, argv, extra_env=None, stdin=None):
        env = dict(self.env)
        if extra_env:
            forbidden = {"HOME", "XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS",
                         "AT_SPI_BUS_ADDRESS", "DBUS_STARTER_ADDRESS", "ATSPI_DBUS_IMPLEMENTATION"}
            if forbidden.intersection(extra_env):
                raise RuntimeError("QA app cannot override its private bus/runtime")
            env.update(extra_env)
        require_private_runtime(env["XDG_RUNTIME_DIR"])
        proc = subprocess.Popen(
            argv,
            env=env,
            stdin=stdin,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            start_new_session=True,
        )
        self.procs.append(proc)
        return proc

    def hypr(self, *args):
        result = subprocess.run(
            ["hyprctl", *args],
            env=self.env,
            capture_output=True,
            text=True,
            timeout=8,
        )
        return result.stdout

    def clients(self):
        raw = self.hypr("clients", "-j")
        try:
            return json.loads(raw)
        except json.JSONDecodeError:
            return []

    def wait_client(self, title, timeout=6):
        deadline = time.time() + timeout
        while time.time() < deadline:
            for client in self.clients():
                if client.get("title") == title:
                    return client
            time.sleep(0.15)
        raise AssertionError(f"nested client {title!r} did not map")

    def activewindow(self):
        path = self.runtime / "hypr" / self.signature / ".socket.sock"
        with socket.socket(socket.AF_UNIX) as sock:
            sock.settimeout(1.5)
            sock.connect(str(path))
            sock.sendall(b"j/activewindow")
            buf = bytearray()
            while True:
                chunk = sock.recv(4096)
                if not chunk:
                    break
                buf.extend(chunk)
        return json.loads(buf.decode() or "{}")

    def _private_probe(self, *args):
        self._assert_live_a11y_unchanged()
        result = subprocess.run([sys.executable, __file__, "--private-probe", *args],
                                env=self.env, text=True, capture_output=True, timeout=8, check=True)
        self._assert_live_a11y_unchanged()
        return json.loads(result.stdout)

    def atspi_snapshot(self):
        return self._private_probe("snapshot")

    def find_app(self, pid=None, name_substr=None, timeout=5):
        deadline = time.time() + timeout
        last = []
        while time.time() < deadline:
            last = self.atspi_snapshot()
            for app in last:
                if pid is not None and app["pid"] == pid:
                    return app
                if name_substr and name_substr.lower() in app["name"].lower():
                    return app
            time.sleep(0.15)
        raise AssertionError(f"AT-SPI app not found pid={pid} name={name_substr} seen={[a['name'] for a in last]}")

    def grab_editable(self, app_name, password=False):
        return self._private_probe("grab", app_name, "1" if password else "0")

    def start_helper(self):
        proc = self.launch(HELPER)
        time.sleep(0.4)
        return proc

    def helper_rows(self, proc, wait_s=0.8):
        rows = []
        if proc.stdout is None:
            return rows
        os.set_blocking(proc.stdout.fileno(), False)
        deadline = time.time() + wait_s
        idle_until = time.time() + 0.2
        while time.time() < deadline:
            line = proc.stdout.readline()
            if not line:
                if time.time() >= idle_until and rows:
                    break
                time.sleep(0.05)
                continue
            line = line.strip()
            if not line:
                continue
            rec = json.loads(line)
            if set(rec) != {"address", "sensitive", "generation"}:
                raise AssertionError(f"helper emitted unexpected keys: {sorted(rec)}")
            rows.append(rec)
            idle_until = time.time() + 0.2
        return rows

    def start_im(self, binary):
        fifo = self.runtime / f"osk-im-{time.time_ns()}.stdin"
        os.mkfifo(fifo, 0o600)
        hold = os.open(fifo, os.O_RDWR)
        self._im_hold = hold
        proc = subprocess.Popen(
            [str(binary), "osk", "serve"],
            env=self.env,
            stdin=hold,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            start_new_session=True,
        )
        self.procs.append(proc)
        time.sleep(0.4)
        return proc

    def im_states(self, proc, wait_s=0.4):
        rows = []
        if proc.stdout is None:
            return rows
        os.set_blocking(proc.stdout.fileno(), False)
        deadline = time.time() + wait_s
        while time.time() < deadline:
            line = proc.stdout.readline()
            if not line:
                time.sleep(0.05)
                continue
            rec = json.loads(line)
            if rec.get("type") == "state":
                rows.append(rec)
        return rows

    def _spawn(self, argv, env=None):
        env = env or self.env
        if require_private_runtime(env["XDG_RUNTIME_DIR"]) != self.runtime.resolve():
            raise RuntimeError("QA child runtime differs from its session")
        proc = subprocess.Popen(
            argv,
            env=env,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            start_new_session=True,
        )
        self.procs.append(proc)
        return proc

    def _wait(self, pred, timeout, label):
        deadline = time.time() + timeout
        while time.time() < deadline:
            if pred():
                return
            time.sleep(0.1)
        raise RuntimeError(f"timed out waiting for {label}")

    def _assert_live_a11y_unchanged(self):
        if live_a11y_fingerprint() != self._live_a11y_before:
            raise RuntimeError("live accessibility socket changed during private QA")

    def _a11y_ready(self):
        try:
            from gi.repository import Gio, GLib
            bus = Gio.DBusConnection.new_for_address_sync(
                self.env["DBUS_SESSION_BUS_ADDRESS"],
                Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT
                | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, None, None,
            )
            result = bus.call_sync(
                "org.a11y.Bus", "/org/a11y/bus", "org.a11y.Bus", "GetAddress",
                None, GLib.VariantType.new("(s)"), Gio.DBusCallFlags.NONE, 500, None,
            )
            address = private_bus_address(result.unpack()[0], self.runtime)
            # Verify actual connection, not merely launcher activation.
            conn = Gio.DBusConnection.new_for_address_sync(
                address, Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT
                | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, None, None,
            )
            conn.close_sync(None)
            self.env["AT_SPI_BUS_ADDRESS"] = address
            return True
        except (OSError, GLib.Error):
            return False

    def _enable_a11y(self):
        import gi

        gi.require_version("Gio", "2.0")
        from gi.repository import Gio, GLib

        bus = Gio.DBusConnection.new_for_address_sync(
            self.env["DBUS_SESSION_BUS_ADDRESS"],
            Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT
            | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION,
            None,
            None,
        )
        bus.call_sync(
            "org.a11y.Bus",
            "/org/a11y/bus",
            "org.freedesktop.DBus.Properties",
            "Set",
            GLib.Variant("(ssv)", ("org.a11y.Status", "IsEnabled", GLib.Variant("b", True))),
            None,
            Gio.DBusCallFlags.NONE,
            1000,
            None,
        )

    def _hypr_ready(self):
        hypr = self.runtime / "hypr"
        if not hypr.is_dir():
            return False
        sigs = [p.name for p in hypr.iterdir() if p.is_dir()]
        if not sigs:
            return False
        self.signature = sigs[0]
        sock = hypr / self.signature / ".socket.sock"
        if not sock.exists():
            return False
        env = dict(self.env, HYPRLAND_INSTANCE_SIGNATURE=self.signature)
        result = subprocess.run(
            ["hyprctl", "version"], env=env, capture_output=True, text=True
        )
        return result.returncode == 0

    @staticmethod
    def _x_sockets():
        root = pathlib.Path("/tmp/.X11-unix")
        if not root.is_dir():
            return set()
        return {p.name for p in root.iterdir() if p.name.startswith("X")}


def _safe_pid(acc):
    try:
        return int(acc.get_process_id())
    except Exception:
        return None


def _node_meta(acc):
    import gi

    gi.require_version("Atspi", "2.0")
    from gi.repository import Atspi, GLib

    try:
        role = int(acc.get_role())
        st = acc.get_state_set()
    except GLib.GError:
        return None
    flags = []
    for name in (
        "FOCUSED",
        "ACTIVE",
        "EDITABLE",
        "READ_ONLY",
        "ENABLED",
        "SENSITIVE",
        "SHOWING",
        "VISIBLE",
        "DEFUNCT",
    ):
        if st.contains(getattr(Atspi.StateType, name)):
            flags.append(name)
    return {"role": role, "states": flags}


def _walk_meta(acc, out, depth=0):
    if acc is None or depth > 12:
        return
    meta = _node_meta(acc)
    if meta is None:
        return
    if meta["role"] in (16, 23, 40, 60, 61, 69, 79, 95) or "FOCUSED" in meta["states"] or "EDITABLE" in meta["states"]:
        out.append(meta)
    try:
        count = acc.get_child_count()
    except Exception:
        return
    for i in range(min(count, 60)):
        try:
            child = acc.get_child_at_index(i)
        except Exception:
            continue
        _walk_meta(child, out, depth + 1)


def _find_editable(acc, role=None):
    import gi

    gi.require_version("Atspi", "2.0")
    from gi.repository import Atspi

    if acc is None:
        return None
    st = acc.get_state_set()
    if st.contains(Atspi.StateType.EDITABLE) and (role is None or int(acc.get_role()) == role):
        if role is not None or int(acc.get_role()) != 40:
            return acc
    for i in range(acc.get_child_count()):
        found = _find_editable(acc.get_child_at_index(i), role)
        if found is not None:
            return found
    return None


def _atspi_snapshot_private():
    import gi

    gi.require_version("Atspi", "2.0")
    from gi.repository import Atspi

    Atspi.init()
    desktop = Atspi.get_desktop(0)
    apps = []
    if desktop is None:
        return apps
    for i in range(desktop.get_child_count()):
        app = desktop.get_child_at_index(i)
        if app is None:
            continue
        rec = {
            "name": app.get_name() or "",
            "pid": _safe_pid(app),
            "nodes": [],
        }
        _walk_meta(app, rec["nodes"])
        apps.append(rec)
    return apps



def _grab_editable_private(app_name, password=False):
    import gi

    gi.require_version("Atspi", "2.0")
    from gi.repository import Atspi

    Atspi.init()
    desktop = Atspi.get_desktop(0)
    target_role = 40 if password else None
    for i in range(desktop.get_child_count()):
        app = desktop.get_child_at_index(i)
        if app is None or app_name.lower() not in (app.get_name() or "").lower():
            continue
        node = _find_editable(app, target_role)
        if node is None:
            raise AssertionError(f"no editable AT-SPI node in {app_name}")
        if not node.grab_focus():
            raise AssertionError(f"AT-SPI grab_focus failed for {app_name}")
        time.sleep(0.35)
        return _node_meta(node)
    raise AssertionError(f"AT-SPI application {app_name} missing")



if __name__ == "__main__":
    # A fresh process is required: GLib/libatspi caches session state.
    if len(sys.argv) < 3 or sys.argv[1] != "--private-probe":
        raise SystemExit("only private QA metadata probes are supported")
    runtime = require_private_runtime(os.environ["XDG_RUNTIME_DIR"])
    private_bus_address(os.environ["DBUS_SESSION_BUS_ADDRESS"], runtime)
    private_bus_address(os.environ["AT_SPI_BUS_ADDRESS"], runtime)
    if sys.argv[2:] == ["snapshot"]:
        result = _atspi_snapshot_private()
    elif len(sys.argv) == 5 and sys.argv[2] == "grab" and sys.argv[4] in ("0", "1"):
        result = _grab_editable_private(sys.argv[3], sys.argv[4] == "1")
    else:
        raise SystemExit("invalid private QA probe")
    print(json.dumps(result))
