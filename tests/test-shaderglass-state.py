#!/usr/bin/env python3
# AI-hint: The ShaderGlass checks that need a ShaderGlass checkout (MIOS_SHADERGLASS_SRC) or a live nested session (MIOS_LIVE_NESTED=1): the WineCap patch against that source, and profiles and panes that survive every transition of real ShaderGlass, with an older miosd as the control. Everything else is in the Rust test tables.
# AI-related: src/mios-rs/mios-tests/src/hyprland_and_3d/shaderglass.rs, src/mios-rs/miosd/src/shaderglass/state.rs, usr/share/mios/shaderglass/patches/winecap-mios-portal.patch, usr/share/mios/mios.toml [desktop.shaderglass.state]
# AI-functions: Source, LiveNested, LiveMobile, Portal, Nested
"""ShaderGlass state checks against its source and a live nested session."""

from __future__ import annotations

import json
import os
import re
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
import tomllib
import unittest
import uuid
from pathlib import Path

ROOT = Path(os.environ.get("MIOS_TEST_ROOT") or Path(__file__).resolve().parents[1])
SSOT = Path(os.environ.get("MIOS_VENDOR_TOML_UNDER_TEST") or ROOT / "usr/share/mios/mios.toml")
PATCH = ROOT / "usr/share/mios/shaderglass/patches/winecap-mios-portal.patch"
SG_SRC = Path(os.environ.get("MIOS_SHADERGLASS_SRC") or "/home/mios/mios-desktop-work-1/shaderglass-src")


def run(cmd, env=None, timeout=60, cwd=None):
    return subprocess.run([str(c) for c in cmd], capture_output=True, text=True, env=env, timeout=timeout, cwd=cwd)


def ssot() -> dict:
    with open(SSOT, "rb") as f:
        return tomllib.load(f)


def prefix_processes(prefix: Path) -> list[int]:
    """This user's processes running in Wine prefix `prefix` (WINEPREFIX in their environment)."""
    needle = f"WINEPREFIX={prefix}".encode()
    pids = []
    for d in Path("/proc").iterdir():
        if not d.name.isdigit():
            continue
        try:
            if d.stat().st_uid != os.getuid():
                continue
            env = (d / "environ").read_bytes().split(b"\0")
        except OSError:
            continue
        if needle in env:
            pids.append(int(d.name))
    return pids


def drain_prefix(prefix: Path, timeout: float = 30) -> None:
    """Wait until no process of a private test prefix is left (two wineservers on one prefix -- one of them in
    the negative control's private /tmp -- would corrupt it); SIGKILL what is still there after `timeout`."""
    until = time.monotonic() + timeout
    while prefix_processes(prefix) and time.monotonic() < until:
        time.sleep(0.5)
    for pid in prefix_processes(prefix):
        try:
            os.kill(pid, signal.SIGKILL)
        except ProcessLookupError:
            pass


def session_key(runtime) -> str:
    """The supervisor session a runtime directory belongs to (miosd unit_instance): "overlay" for the user
    manager's /run/user/<uid>, else "overlay-<FNV-1a of the directory, low 32 bits>"."""
    if str(runtime) == f"/run/user/{os.getuid()}":
        return "overlay"
    h = 0xcbf29ce484222325
    for b in str(runtime).encode():
        h ^= b
        h = (h * 0x100000001b3) & 0xFFFFFFFFFFFFFFFF
    return f"overlay-{h & 0xFFFFFFFF:08x}"


def attached_of(doc: dict, runtime) -> list:
    """A session's attached-pane record in state.json (per session; the first store version had one list)."""
    if "sessions" in doc:
        return ((doc.get("sessions") or {}).get(session_key(runtime)) or {}).get("attached", [])
    return doc.get("attached", [])


def pane_rec(address: str, cls: str = "kitty") -> dict:
    return {"address": address, "pid": 1, "stable_id": "", "class": cls, "setup": False}


def miosd(var: str, default: str | None) -> str | None:
    b = os.environ.get(var) or default
    if not b or not os.access(b, os.X_OK):
        return None
    return b if run([b, "shaderglass", "--help"]).returncode == 0 else None


@unittest.skipUnless((SG_SRC / "ShaderGlass/resource.h").is_file(), f"no ShaderGlass checkout at {SG_SRC} (MIOS_SHADERGLASS_SRC)")
class Source(unittest.TestCase):
    def test_winecap_command_channel_uses_shaderglass_menu_ids(self) -> None:
        text = PATCH.read_text(encoding="utf-8")
        ids = dict(re.findall(r"#define MIOS_(ID[A-Z_]*) (\d+)", text))
        res = SG_SRC / "ShaderGlass/resource.h"
        self.assertEqual(len(ids), 3)
        real = dict(re.findall(r"#define (\w+)\s+(\d+)", res.read_text(encoding="utf-8", errors="replace")))
        for name, value in ids.items():
            self.assertEqual(real.get(name), value, f"{name}: patch {value}, ShaderGlass {real.get(name)}")
        # Negative control: a wrong id is caught by the same comparison.
        self.assertNotEqual(real.get("IDM_SHADER_NEXT"), str(int(ids["IDM_SHADER_NEXT"]) + 1))

    def test_patch_applies_to_the_installed_release_tag(self) -> None:
        installed = Path("/usr/lib/mios/shaderglass/INSTALLED.json")
        ref = json.loads(installed.read_text())["source_commit"] if installed.is_file() else "HEAD"
        with tempfile.TemporaryDirectory() as t:
            arch = subprocess.run(["git", "-C", str(SG_SRC), "archive", ref, "WineCap"], capture_output=True, check=True).stdout
            subprocess.run(["tar", "x", "-C", t], input=arch, check=True)
            r = run(["git", "apply", "--check", str(PATCH)], cwd=t)
            self.assertEqual(r.returncode, 0, r.stderr)


# ---------------------------------------------------------------- live nested


class Portal:
    """A private D-Bus session with xdg-permission-store, xdg-desktop-portal-hyprland (bound to the nested
    compositor, with a picker that runs the miosd under test) and xdg-desktop-portal. Nothing is activated."""

    def __init__(self, work: Path, nested_env: dict, picker_miosd: str):
        self.work = work
        self.procs = []
        bus = work / "bus"
        (bus / "services").mkdir(parents=True, mode=0o700)
        (bus / "session.conf").write_text(f"""<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN" "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig><type>session</type><keep_umask/><listen>unix:path={bus}/bus</listen><servicedir>{bus}/services</servicedir>
<policy context="default"><allow send_destination="*" eavesdrop="true"/><allow eavesdrop="true"/><allow own="*"/></policy></busconfig>
""")
        self.address = f"unix:path={bus}/bus"
        picker = work / "picker.sh"
        picker.write_text(f'#!/bin/bash\necho "$(date +%T) $*" >> {work}/picker.log\nexec {picker_miosd} shaderglass pick "$@"\n')
        picker.chmod(0o700)
        hypr = Path(nested_env["XDG_CONFIG_HOME"]) / "hypr"
        hypr.mkdir(parents=True, exist_ok=True)
        (hypr / "xdph.conf").write_text(f"screencopy {{\n    allow_token_by_default = true\n    custom_picker_binary = {picker}\n}}\n")
        self.env = dict(nested_env, DBUS_SESSION_BUS_ADDRESS=self.address)
        self.start(["dbus-daemon", f"--config-file={bus}/session.conf", "--nofork"], "bus")
        for _ in range(50):
            if (bus / "bus").exists():
                break
            time.sleep(0.1)
        self.start(["/usr/libexec/xdg-permission-store"], "perm")
        time.sleep(0.5)
        self.start(["/usr/libexec/xdg-desktop-portal-hyprland"], "xdph")
        time.sleep(1.5)
        self.start(["/usr/libexec/xdg-desktop-portal", "-r"], "xdp")

    def start(self, argv, name):
        self.procs.append(subprocess.Popen(argv, env=self.env, stdout=open(self.work / f"{name}.log", "w"),
                                           stderr=subprocess.STDOUT, start_new_session=True))

    def sources(self) -> int:
        r = run(["busctl", "--user", "get-property", "org.freedesktop.portal.Desktop", "/org/freedesktop/portal/desktop",
                 "org.freedesktop.portal.ScreenCast", "AvailableSourceTypes"], env=self.env, timeout=10)
        return int(r.stdout.split()[-1]) if r.returncode == 0 and r.stdout.split() else 0

    def close(self):
        for p in reversed(self.procs):
            if p.poll() is None:
                p.terminate()
        for p in self.procs:
            try:
                p.wait(timeout=5)
            except subprocess.TimeoutExpired:
                p.kill()


class Nested:
    """An owned nested MiOS PiP session (mios-gen nested-session --layout pip), or the one MIOS_NESTED_SESSION
    names (its runtime directory) when a driver reuses it."""

    def __init__(self, work: Path, vendor: Path, launcher: str | None = None):
        self.launcher = None
        reuse = None if launcher else os.environ.get("MIOS_NESTED_SESSION")
        if reuse:
            self.dir = Path(reuse)
        else:
            env = {k: v for k, v in os.environ.items() if k not in ("MIOS_TOML",)}
            env["MIOS_VENDOR_TOML"] = str(vendor)
            self.launcher = subprocess.Popen([launcher or "/usr/bin/mios-gen", "nested-session", "--layout", "pip"], env=env,
                                             stdout=open(work / "launcher.log", "w"), stderr=subprocess.STDOUT, start_new_session=True)
            self.dir = Path(os.environ["XDG_RUNTIME_DIR"]) / f"mios-nested-desktop-{self.launcher.pid}"
        for _ in range(300):
            if (self.dir / "session.json").is_file():
                break
            time.sleep(0.2)
        else:
            if self.launcher:
                os.killpg(self.launcher.pid, signal.SIGTERM)
                self.launcher.wait(timeout=20)
            raise RuntimeError(f"no nested session descriptor in {self.dir}")
        s = json.loads((self.dir / "session.json").read_text())
        self.pid = s["instance"]["pid"]
        self.env = {"XDG_RUNTIME_DIR": str(self.dir), "HYPRLAND_INSTANCE_SIGNATURE": s["instance"]["instance"],
                    "WAYLAND_DISPLAY": s["instance"]["wl_socket"], "PIPEWIRE_RUNTIME_DIR": os.environ.get("XDG_RUNTIME_DIR", f"/run/user/{os.getuid()}"),
                    "XDG_CURRENT_DESKTOP": "Hyprland"}

    def close(self):
        if self.launcher:
            try:
                os.kill(self.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
            try:
                self.launcher.wait(timeout=20)
            except subprocess.TimeoutExpired:
                self.launcher.kill()


@unittest.skipUnless(os.environ.get("MIOS_LIVE_NESTED") == "1", "live nested ShaderGlass is opt-in (MIOS_LIVE_NESTED=1)")
class LiveNested(unittest.TestCase):
    """Real ShaderGlass in an owned nested PiP session. The primary compositor and the operator's prefix, state,
    portal and user manager are never touched: every XDG home, the D-Bus session and the Wine prefix are private."""

    @classmethod
    def setUpClass(cls) -> None:
        cls.new = miosd("MIOS_SHADERGLASS_MIOSD", None)
        cls.old = miosd("MIOS_SHADERGLASS_OLD_MIOSD", "/usr/bin/miosd")
        cls.base = miosd("MIOS_SHADERGLASS_BASE_MIOSD", None)
        cls.install = os.environ.get("MIOS_SHADERGLASS_INSTALL_DIR")
        cls.old_install = os.environ.get("MIOS_SHADERGLASS_OLD_INSTALL_DIR", "/usr/lib/mios/shaderglass")
        if not cls.new or not cls.install:
            raise unittest.SkipTest("set MIOS_SHADERGLASS_MIOSD and MIOS_SHADERGLASS_INSTALL_DIR (private install with the candidate WineCap)")
        # Evidence is opt-in: a caller-supplied MIOS_LIVE_OUT is kept; the temporary default
        # is removed after tearDownClass writes results.json (and when setUpClass fails).
        cls.work = Path(os.environ.get("MIOS_LIVE_OUT") or tempfile.mkdtemp(prefix="mios-sg-state-"))
        if not os.environ.get("MIOS_LIVE_OUT"):
            cls.addClassCleanup(shutil.rmtree, cls.work, True)
        cls.work.mkdir(parents=True, exist_ok=True)
        cls.work.chmod(0o700)
        cls.results = []
        home = cls.work / "home"
        for d in ("data", "state", "config", "cache"):
            (home / d).mkdir(parents=True, exist_ok=True, mode=0o700)
        if os.environ.get("MIOS_SHADERGLASS_PREFIX_FROM"):
            dst = home / "data/mios/shaderglass/prefix"
            if not dst.exists():
                dst.parent.mkdir(parents=True, exist_ok=True)
                shutil.copytree(os.environ["MIOS_SHADERGLASS_PREFIX_FROM"], dst, symlinks=True)
        text = SSOT.read_text()
        # Always the Wine Wayland driver here. The vendor x11 driver needs DISPLAY, and an X client resolves ":N"
        # through the abstract socket @/tmp/.X11-unix/XN first -- a network-namespace name a private /tmp does not
        # isolate -- so a nested pane on X11 could open on the operator's own XWayland.
        text = re.sub(r'(?m)^driver = "x11"', 'driver = "wayland"', text, count=1)
        cls.vendors = {}
        for label, inst in (("new", cls.install), ("old", cls.old_install)):
            v = cls.work / f"mios-{label}.toml"
            v.write_text(text.replace('install_dir = "/usr/lib/mios/shaderglass"', f'install_dir = "{inst}"', 1)
                         .replace('update_dir = "/usr/local/lib/mios/shaderglass"', f'update_dir = "{cls.work / "no-update"}"', 1))
            cls.vendors[label] = v
        (cls.work / "user.toml").write_text("")
        # Guard: nothing under test may reach the operator's user manager (the installed miosd imports the
        # compositor environment and restarts portal units from its launch path).
        guard = cls.work / "guard-bin"
        guard.mkdir(exist_ok=True)
        (guard / "systemctl").write_text(f'#!/bin/sh\necho "$(date +%T) blocked systemctl $*" >> {cls.work}/guard.log\nexit 1\n')
        (guard / "systemctl").chmod(0o700)
        # The session's projector: the candidate mios-gen when the installed one predates the SSOT under test.
        cls.nested = Nested(cls.work, cls.vendors["new"], os.environ.get("MIOS_NESTED_LAUNCHER"))
        cls.base_env = {k: v for k, v in os.environ.items() if k not in ("DISPLAY", "MIOS_TOML", "MIOS_VENDOR_TOML")}
        cls.base_env.update(cls.nested.env)
        cls.base_env["PATH"] = f"{guard}:{cls.base_env.get('PATH', '/usr/bin:/bin')}"
        cls.base_env.update(XDG_DATA_HOME=str(home / "data"), XDG_STATE_HOME=str(home / "state"),
                            XDG_CONFIG_HOME=str(home / "config"), XDG_CACHE_HOME=str(home / "cache"),
                            MIOS_USER_TOML=str(cls.work / "user.toml"), MIOS_USER_TOML_D=str(cls.work / "user.d"),
                            MIOS_HOST_TOML=str(cls.work / "no-host.toml"))
        try:
            cls.portal = Portal(cls.work, dict(cls.base_env, MIOS_VENDOR_TOML=str(cls.vendors["new"])), cls.new)
        except BaseException:
            cls.nested.close()
            raise
        cls.serve = None
        cls.target = None
        cls.target_proc = None

    @classmethod
    def tearDownClass(cls) -> None:
        try:
            if cls.serve and cls.serve.poll() is None:
                cls.ctl({"cmd": "stop"})
                try:
                    cls.serve.wait(timeout=20)
                except subprocess.TimeoutExpired:
                    cls.serve.kill()
            if cls.target:
                cls.hypr_eval(f"pcall(function() hl.dispatch(hl.dsp.window.close({{window='address:{cls.target}'}})) end)")
            cls.drain_wine()
        finally:
            cls.portal.close()
            cls.nested.close()
            (cls.work / "results.json").write_text(json.dumps(cls.results, indent=2))

    # ---- helpers
    @classmethod
    def env_for(cls, label="new"):
        e = dict(cls.base_env, DBUS_SESSION_BUS_ADDRESS=cls.portal.address, MIOS_VENDOR_TOML=str(cls.vendors[label]))
        return e

    @classmethod
    def hypr(cls, *a):
        return run(["hyprctl", *a], env=cls.env_for(), timeout=20)

    @classmethod
    def hypr_eval(cls, lua):
        return cls.hypr("eval", lua)

    @classmethod
    def clients(cls):
        try:
            return json.loads(cls.hypr("-j", "clients").stdout or "[]")
        except ValueError:
            return []

    @classmethod
    def client(cls, address):
        return next((c for c in cls.clients() if c["address"] == address), None)

    @classmethod
    def ctl(cls, req):
        s = socket.socket(socket.AF_UNIX)
        s.settimeout(30)
        try:
            s.connect(str(cls.nested.dir / "mios/shaderglass/control.sock"))
            s.sendall((json.dumps(req) + "\n").encode())
            return json.loads(s.makefile().readline())
        except OSError as e:
            return {"ok": False, "error": str(e)}
        finally:
            s.close()

    def check(self, name, ok, detail=""):
        self.results.append({"check": name, "ok": bool(ok), "detail": str(detail)[:600]})
        print(f"{'PASS' if ok else 'FAIL'} {name} {str(detail)[:300]}", flush=True)
        return ok

    def wait(self, pred, timeout=60.0, step=0.25):
        until = time.monotonic() + timeout
        while time.monotonic() < until:
            v = pred()
            if v:
                return v
            time.sleep(step)
        return None

    def start_serve(self, binary, label, env_label=None):
        env_label = env_label or label
        log = open(self.work / f"serve-{label}-{len(self.results)}.log", "w")
        argv = [binary, "shaderglass", "serve"]
        if label == "old":
            # The installed miosd writes the primary session's hand-over files (/tmp/mios-shaderglass.state,
            # /tmp/mios-shaderglass-3d-request.txt) whatever compositor it serves: give it a private /tmp so the
            # negative control never rewrites or consumes the operator's.
            argv = ["bwrap", "--die-with-parent", "--bind", "/", "/", "--dev-bind", "/dev", "/dev", "--tmpfs", "/tmp", *argv]
        type(self).serve = subprocess.Popen(argv, env=self.env_for(env_label), stdout=log,
                                            stderr=subprocess.STDOUT, start_new_session=True)
        self.assertTrue(self.wait(lambda: self.ctl({"cmd": "ping"}).get("ok"), 20), f"{label} supervisor answers")

    def stop_serve(self):
        if self.serve and self.serve.poll() is None:
            self.ctl({"cmd": "stop"})
            try:
                self.serve.wait(timeout=30)
            except subprocess.TimeoutExpired:
                self.serve.kill()
                self.serve.wait()
        self.drain_wine()

    @classmethod
    def drain_wine(cls, timeout=30):
        drain_prefix(Path(cls.base_env["XDG_DATA_HOME"]) / "mios/shaderglass/prefix", timeout)

    def pane(self):
        st = self.ctl({"cmd": "status"})
        return next((p for p in st.get("panes", []) if p.get("target") == self.target), None)

    def mapped_pane(self, timeout=90):
        def ok():
            p = self.pane()
            if p and p.get("window") and p.get("state") in ("overlay", "setup"):
                c = self.client(p["window"])
                if c and c["title"].startswith("ShaderGlass ("):
                    return p, c
            return None
        return self.wait(ok, timeout)

    def shader_in_title(self, pane_addr):
        c = self.client(pane_addr)
        m = re.match(r"^ShaderGlass \((.*)\)$", c["title"]) if c else None
        return [x.strip() for x in m.group(1).split(",")] if m else []

    def shader_of(self, pane_addr):
        """The shader a capturing pane shows (its title's first field), None before it captures."""
        parts = self.shader_in_title(pane_addr)
        return parts[0] if parts and parts[0] != "no input selected" else None

    def pick_in_setup(self, pane_addr, before, timeout=15):
        """Setup mode on (menu, focus), ShaderGlass' own next-shader key typed into the Wine window -- the
        operator picking a shader inside ShaderGlass -- then setup off. Returns (setup replies, picked shader)."""
        r1 = self.ctl({"cmd": "setup", "target": self.target})
        time.sleep(1.5)
        picked = None
        for _ in range(3):
            # A real key press and release on the focused pane (hl.send_shortcut never reaches winewayland).
            for st in ("down", "up"):
                self.hypr_eval(f"hl.dispatch(hl.dsp.send_key_state({{mods='',key='n',state='{st}',window='address:{pane_addr}'}}))")
                time.sleep(0.05)
            picked = self.wait(lambda: (lambda s: s if s and s != before else None)(self.shader_of(pane_addr)), timeout / 3)
            if picked:
                break
        r2 = self.ctl({"cmd": "setup", "target": self.target})
        return (r1, r2), picked

    def default_profile(self):
        p = Path(self.base_env["XDG_DATA_HOME"]) / "mios/shaderglass/prefix/drive_c/users"
        found = list(p.glob("*/AppData/Local/ShaderGlassDefault.sgp"))
        return found[0].read_bytes() if found else None

    def state(self):
        f = Path(self.base_env["XDG_STATE_HOME"]) / "mios/shaderglass/state.json"
        return json.loads(f.read_text()) if f.is_file() else {}

    def attached(self):
        return attached_of(self.state(), self.nested.dir)

    def open_target(self):
        cls = type(self)
        name = "mios-sg-state-" + uuid.uuid4().hex[:6]
        script = self.work / "target.py"
        script.write_text("import os,signal\ndef d(*_):\n os.write(1,(chr(27)+'[48;2;30;60;220m'+chr(27)+'[2J'+chr(27)+'[H'+'MiOS ShaderGlass state target').encode())\n"
                          "signal.signal(signal.SIGWINCH,d)\nd()\nwhile True: signal.pause()\n")
        self.hypr_eval(f"hl.dispatch(hl.dsp.exec_cmd('alacritty --class {name} --title MiOS-sg-state -o window.opacity=1.0 -e {sys.executable} {script}'))")
        c = self.wait(lambda: next((c for c in self.clients() if c["class"] == name), None), 30)
        self.assertIsNotNone(c, "target mapped")
        cls.target = c["address"]
        w = f"'address:{cls.target}'"
        # Odd sizes: a pane one pixel off would show here.
        self.hypr_eval(f"hl.dispatch(hl.dsp.window.float({{action='enable',window={w}}})); hl.dispatch(hl.dsp.window.resize({{x=801,y=503,window={w}}})); hl.dispatch(hl.dsp.window.move({{x=97,y=141,window={w}}}))")
        time.sleep(1.0)

    def geometry_matches(self, pane_addr, timeout=10):
        def same():
            t, p = self.client(self.target), self.client(pane_addr)
            if t and p and t["at"] == p["at"] and t["size"] == p["size"]:
                return (t["at"], t["size"])
            return None
        got = self.wait(same, timeout, 0.2)
        t, p = self.client(self.target), self.client(pane_addr)
        return got, (t and (t["at"], t["size"]), p and (p["at"], p["size"]))

    # ---- the scenario (one ordered test: every step depends on the live state of the previous one)
    def test_profile_and_window_state_survive_every_transition(self) -> None:
        self.assertTrue(self.wait(lambda: self.portal.sources() != 0, 20), "private portal offers ScreenCast")
        self.open_target()

        # ---- negative control: the installed miosd + WineCap loses the operator's choice
        if self.old:
            env = self.env_for("old")
            r = run([self.new, "shaderglass", "prefix"], env=self.env_for("new"), timeout=400)
            self.check("[setup] private prefix with the seeded default profile", r.returncode == 0, r.stdout + r.stderr)
            self.start_serve(self.old, "old")
            self.ctl({"cmd": "attach", "target": self.target, "setup": False})
            got = self.mapped_pane()
            self.check("[old] pane mapped", got, got and got[1]["title"])
            if got:
                time.sleep(3.0)
                st = self.pane() or {}
                self.check("[old] NEGATIVE CONTROL: the installed WineCap/miosd has no command channel",
                           not st.get("command_channel"), st)
                same, geo = self.geometry_matches(got[0]["window"], 6)
                self.results.append({"check": "[old] observation: pane vs target geometry (not asserted)", "ok": True, "detail": str((same, geo))})
                print(f"OBSERVE [old] geometry {same} {geo}", flush=True)
                first = self.wait(lambda: self.shader_of(got[0]["window"]), 30)
                replies, changed = self.pick_in_setup(got[0]["window"], first)
                self.check("[old] a shader picked inside ShaderGlass in setup mode", changed, f"{first} -> {changed} {replies}")
                self.ctl({"cmd": "detach", "target": self.target})
                self.wait(lambda: self.pane() is None, 30)
                self.ctl({"cmd": "attach", "target": self.target, "setup": False})
                again = self.mapped_pane()
                after = again and self.wait(lambda: self.shader_of(again[0]["window"]), 30)
                self.check("[old] NEGATIVE CONTROL: after detach/attach the picked shader is lost (back to the default)",
                           again and changed and after == first and after != changed, f"picked {changed}, relaunched with {after}")
                self.ctl({"cmd": "detach", "target": self.target})
                self.wait(lambda: self.pane() is None, 30)
            self.stop_serve()
        else:
            r = run([self.new, "shaderglass", "prefix"], env=self.env_for("new"), timeout=400)
            self.check("[setup] private prefix", r.returncode == 0, r.stdout + r.stderr)

        default_before = self.default_profile()
        self.check("[setup] the operator default profile exists", default_before, len(default_before or b""))

        # ---- candidate
        self.start_serve(self.new, "new")
        r = run([self.new, "shaderglass", "attach", "--window", self.target], env=self.env_for("new"), timeout=60)
        self.check("[new] attach through the client", r.returncode == 0, r.stdout + r.stderr)
        got = self.mapped_pane()
        self.assertTrue(self.check("[new] pane mapped", got, got and got[1]["title"]))
        pane, pc = got
        self.check("[new] the pane floats and is pinned (rules missed it under winewayland)",
                   self.wait(lambda: (lambda c: c and c["floating"] and c["pinned"])(self.client(pane["window"])), 10), pc)
        same, geo = self.geometry_matches(pane["window"])
        self.check("[new] pane exactly over the target (no 1 px drift)", same, geo)
        self.check("[new] WineCap command channel ready", self.wait(lambda: (self.pane() or {}).get("command_channel"), 20), self.pane())
        start_shader = self.wait(lambda: self.shader_of(pane["window"]), 30)

        r = run([self.new, "shaderglass", "cycle", "--window", self.target], env=self.env_for("new"), timeout=60)
        reply = json.loads(r.stdout or "{}") if r.returncode == 0 else {}
        self.check("[new] cycle runs inside ShaderGlass and saves", reply.get("via") == "winecap" and reply.get("shader"), r.stdout + r.stderr)
        chosen = self.wait(lambda: (lambda s: s if s and s != start_shader else None)(self.shader_of(pane["window"])), 15)
        self.check("[new] the shader changed", chosen, f"{start_shader} -> {chosen}")
        cls_entry = (self.state().get("classes") or {}).get(self.client(self.target)["class"], {})
        saved_name = (cls_entry.get("shader") or "").split("/")[-1]
        self.check("[new] the class profile records the chosen shader", chosen and saved_name and saved_name == chosen, f"{cls_entry} vs {chosen}")
        self.check("[new] the operator default profile is byte-identical after the save", self.default_profile() == default_before)
        shader_name = saved_name

        def same_shader(addr):
            return self.shader_of(addr) == shader_name

        # ---- presentation modes: same process, same shader, same geometry
        pid = pane["pid"]
        w = f"'address:{self.target}'"
        modes = [
            ("maximized", f"hl.dispatch(hl.dsp.window.fullscreen({{window={w},mode='maximized',action='set'}}))",
             f"hl.dispatch(hl.dsp.window.fullscreen({{window={w},mode='maximized',action='unset'}}))"),
            ("fullscreen", f"hl.dispatch(hl.dsp.window.fullscreen({{window={w},mode='fullscreen',action='set'}}))",
             f"hl.dispatch(hl.dsp.window.fullscreen({{window={w},mode='fullscreen',action='unset'}}))"),
            ("PiP (small, pinned)", f"hl.dispatch(hl.dsp.window.pin({{window={w},action='enable'}})); hl.dispatch(hl.dsp.window.resize({{x=361,y=203,window={w}}})); hl.dispatch(hl.dsp.window.move({{x=900,y=600,window={w}}}))",
             f"hl.dispatch(hl.dsp.window.pin({{window={w},action='disable'}})); hl.dispatch(hl.dsp.window.resize({{x=801,y=503,window={w}}})); hl.dispatch(hl.dsp.window.move({{x=97,y=141,window={w}}}))"),
            ("other workspace", f"hl.dispatch(hl.dsp.window.move({{workspace='7',follow=false,window={w}}}))",
             f"hl.dispatch(hl.dsp.window.move({{workspace='1',follow=false,window={w}}}))"),
        ]
        for label, on, off in modes:
            self.hypr_eval(on)
            time.sleep(2.0)
            p_on = self.pane() or {}
            during = same_shader(pane["window"])
            geo_on = self.geometry_matches(pane["window"], 6)[0] if label != "other workspace" else True
            self.hypr_eval(off)
            time.sleep(2.0)
            p_off = self.pane() or {}
            back, geo = self.geometry_matches(pane["window"])
            self.check(f"[new] {label}: same pane process, shader kept, pane follows",
                       p_on.get("pid") == pid and p_off.get("pid") == pid and during and same_shader(pane["window"]) and geo_on and back,
                       f"pid {pid}->{p_on.get('pid')}/{p_off.get('pid')} geo {geo}")
        # Hypr3D room and Theatre. The plugin appends to the host-global /tmp/hypr3d-status.txt, which the
        # operator's own session reads, so the room is entered only when this whole test runs with a private /tmp
        # (the driver: bwrap --bind <dir> /tmp, MIOS_SHADERGLASS_PRIVATE_TMP=<dir>).
        priv = os.environ.get("MIOS_SHADERGLASS_PRIVATE_TMP")
        if priv and os.path.samefile(priv, "/tmp"):
            room = run(["/usr/bin/mios-gen", "hyprland-3d-toggle"], env=self.env_for("new"), timeout=60)
            in_room = self.wait(lambda: self.ctl({"cmd": "status"}).get("hypr3d_room") is True, 20)
            p_room = self.pane() or {}
            self.check("[new] Hypr3D room: the supervisor sees the room, same pane process",
                       in_room and p_room.get("pid") == pid, f"toggle rc={room.returncode} {room.stdout.strip()[:120]} {room.stderr.strip()[:200]}")
            # Theatre: the native maximize of the (pinned, PiP) target inside the room.
            self.hypr_eval(f"hl.dispatch(hl.dsp.window.pin({{window={w},action='enable'}})); hl.dispatch(hl.dsp.window.fullscreen({{window={w},mode='maximized',action='set'}}))")
            time.sleep(3.0)
            p_th = self.pane() or {}
            self.hypr_eval(f"hl.dispatch(hl.dsp.window.fullscreen({{window={w},mode='maximized',action='unset'}})); hl.dispatch(hl.dsp.window.pin({{window={w},action='disable'}})); hl.dispatch(hl.dsp.window.resize({{x=801,y=503,window={w}}})); hl.dispatch(hl.dsp.window.move({{x=97,y=141,window={w}}}))")
            time.sleep(2.0)
            self.check("[new] Theatre (maximized PiP in the room): same pane process", p_th.get("pid") == pid, p_th)
            run(["/usr/bin/mios-gen", "hyprland-3d-toggle"], env=self.env_for("new"), timeout=60)
            left = self.wait(lambda: self.ctl({"cmd": "status"}).get("hypr3d_room") is False, 20)
            back, geo = self.geometry_matches(pane["window"])
            self.check("[new] back from the room: same process, shader kept, pane exactly over the target",
                       left and (self.pane() or {}).get("pid") == pid and same_shader(pane["window"]) and back, geo)
        else:
            self.results.append({"check": "[new] Hypr3D room / Theatre", "ok": True, "detail": "SKIPPED: no private /tmp (MIOS_SHADERGLASS_PRIVATE_TMP)"})
            print("SKIP [new] Hypr3D room / Theatre: no private /tmp", flush=True)

        # ---- detach / re-attach: a new process starts with the class profile
        self.ctl({"cmd": "detach", "target": self.target})
        self.wait(lambda: self.pane() is None, 30)
        self.check("[new] detach saved and kept the default", self.default_profile() == default_before)
        self.ctl({"cmd": "attach", "target": self.target, "setup": False})
        got = self.mapped_pane()
        self.check("[new] re-attach: new process started with the class profile and the chosen shader",
                   got and got[0]["pid"] != pid and got[0].get("profile") and self.wait(lambda: same_shader(got[0]["window"]), 20),
                   got and (got[0], got[1]["title"]))
        pane = got[0]

        # ---- a killed pane is relaunched with its profile
        os.kill(pane["pid"], signal.SIGKILL)
        def relaunched():
            p = self.pane()
            return p if p and p.get("pid") != pane["pid"] and p.get("restarts") == 1 and p.get("window") else None
        rp = self.wait(relaunched, 90)
        self.check("[new] SIGKILLed ShaderGlass is relaunched (restarts=1) with the chosen shader",
                   rp and self.wait(lambda: same_shader(rp["window"]), 30), rp)
        pane = rp or pane

        # ---- a killed supervisor: the next one resumes the very same target
        self.serve.kill()
        self.serve.wait()
        # its ShaderGlass (own session) is still around: stop it as KillMode=mixed would.
        try:
            os.kill(pane["pid"], signal.SIGKILL)
        except ProcessLookupError:
            pass
        self.wait(lambda: not self.client(pane["window"]), 20)
        self.check("[new] the attached record survived the dead supervisor", any(a.get("address") == self.target for a in self.attached()), self.attached())
        self.start_serve(self.new, "new-resumed", "new")
        got = self.mapped_pane()
        self.check("[new] a restarted supervisor resumed the pane with the chosen shader",
                   got and self.wait(lambda: same_shader(got[0]["window"]), 30), got and got[1]["title"])
        pane = got[0] if got else pane

        # ---- setup: ShaderGlass' own menu is shown, the operator picks a shader with ShaderGlass' own keyboard
        # input (a key typed into the Wine window, not a miosd command), leaving setup hides the menu and keeps
        # that pick for the class.
        before_pick = self.shader_of(pane["window"])
        (r1, r2), picked = self.pick_in_setup(pane["window"], before_pick)
        self.check("[new] setup shows ShaderGlass' menu (WineCap reports it)", r1.get("setup") is True and r1.get("menu") is True, r1)
        self.check("[new] a shader picked inside ShaderGlass (its own key, menu shown)", picked, f"{before_pick} -> {picked}")
        self.check("[new] leaving setup hides the menu and saves", r2.get("setup") is False and r2.get("menu") is False and r2.get("saved") is True, r2)
        cls_entry = (self.state().get("classes") or {}).get(self.client(self.target)["class"], {})
        picked_name = (cls_entry.get("shader") or "").split("/")[-1]
        self.check("[new] the Wine-selected shader is the class profile now", picked and picked_name and picked_name == picked, f"{cls_entry} vs {picked}")
        if picked and picked_name:
            shader_name = picked_name
        self.check("[new] menu state idempotent: hiding a hidden menu changes nothing",
                   (self.pane() or {}).get("menu") is False, self.pane())
        same, geo = self.geometry_matches(pane["window"])
        self.check("[new] after setup the pane is exactly over the target again", same, geo)
        # ... and it survives a new pane
        self.ctl({"cmd": "detach", "target": self.target})
        self.wait(lambda: self.pane() is None, 30)
        self.ctl({"cmd": "attach", "target": self.target, "setup": False})
        got = self.mapped_pane()
        self.check("[new] re-attach after the Wine pick starts with the Wine-selected shader",
                   got and self.wait(lambda: same_shader(got[0]["window"]), 20), got and got[1]["title"])
        pane = got[0] if got else pane

        # ---- explicit stop: nothing to resume, default untouched
        self.stop_serve()
        self.check("[new] stop clears the attached record", self.attached() == [], self.attached())
        self.check("[new] the operator default profile is byte-identical at the end", self.default_profile() == default_before)
        failed = [r for r in self.results if not r["ok"]]
        self.assertFalse(failed, json.dumps(failed, indent=1))


    def test_sessions_share_the_store_without_lost_updates(self) -> None:
        """Verifier defect 1, live: another session's supervisor writes state.json while this one runs (a class
        profile it saved and its attached record); this supervisor's next save must keep both."""
        first = len(self.results)
        if not self.target or not self.client(self.target):
            self.open_target()
        f = Path(self.base_env["XDG_STATE_HOME"]) / "mios/shaderglass/state.json"
        other_rt = self.work / "other-session-run"
        other_rt.mkdir(exist_ok=True)
        runs = [("new", self.new)] + ([("base", self.base)] if self.base else [])
        for label, binary in runs:
            self.start_serve(binary, label, "new")
            self.ctl({"cmd": "attach", "target": self.target, "setup": False})
            got = self.mapped_pane()
            if not self.check(f"[{label}] pane mapped", got, got and got[1]["title"]):
                self.stop_serve()
                continue
            self.wait(lambda: (self.pane() or {}).get("command_channel"), 30)
            # Names of this run only: the other run's injected entries may still be in the file.
            other_cls, other_addr = f"org.other.session.{label}", f"0xdead{label.encode().hex()}"
            doc = json.loads(f.read_text()) if f.is_file() else {"version": 1}
            doc.setdefault("classes", {})[other_cls] = {"profile": f"{other_cls}.sgp", "shader": "crt/crt-geom", "saved_ms": 1}
            if label == "new":
                doc.setdefault("sessions", {})[f"overlay-0ther{label}"] = {"runtime": str(other_rt), "attached": [pane_rec(other_addr, other_cls)]}
            else:
                doc["attached"] = list(doc.get("attached", [])) + [pane_rec(other_addr, other_cls)]
            tmp = f.with_suffix(".inject")
            tmp.write_text(json.dumps(doc))
            os.replace(tmp, f)
            before = self.shader_of(got[0]["window"])
            r = self.ctl({"cmd": "cycle", "target": self.target})
            self.wait(lambda: (lambda s: s if s and s != before else None)(self.shader_of(got[0]["window"])), 15)
            time.sleep(1.0)
            after = json.loads(f.read_text())
            kept_class = other_cls in (after.get("classes") or {})
            others = [a for s in (after.get("sessions") or {}).values() for a in s.get("attached", [])] + after.get("attached", [])
            kept_att = any(a.get("address") == other_addr for a in others)
            mine = (after.get("classes") or {}).get(self.client(self.target)["class"], {})
            if label == "new":
                self.check("[new] this session's save is recorded", r.get("ok") and r.get("shader") and mine, (r, mine))
                self.check("[new] another session's class profile survives this supervisor's save", kept_class, after.get("classes"))
                self.check("[new] another session's attached record survives this supervisor's writes", kept_att, after.get("sessions"))
            else:
                self.check("[base] NEGATIVE CONTROL: the branch before this fix loses the other session's entries",
                           not kept_class and not kept_att, f"kept_class={kept_class} kept_attached={kept_att}")
            self.ctl({"cmd": "detach", "target": self.target})
            self.wait(lambda: self.pane() is None, 30)
            self.stop_serve()
        failed = [r for r in self.results[first:] if not r["ok"]]
        self.assertFalse(failed, json.dumps(failed, indent=1))


@unittest.skipUnless(os.environ.get("MIOS_LIVE_NESTED") == "1", "live nested ShaderGlass is opt-in (MIOS_LIVE_NESTED=1)")
class LiveMobile(unittest.TestCase):
    """The [desktop.mobile] tile rule against the ShaderGlass pane rule, in an owned nested PiP session whose
    output the test vendor makes mobile. A window with the pane's class and title (no Wine needed) must map
    floating and pinned. The candidate projector (MIOS_NESTED_LAUNCHER, a mios-gen build) launches the
    session; the installed projector, whose tile rule takes every non-floating window, is the negative control
    (MIOS_NESTED_OLD_LAUNCHER, default /usr/bin/mios-gen)."""

    def run_probe(self, launcher: str, label: str) -> dict:
        work = Path(tempfile.mkdtemp(prefix=f"mios-sg-mobile-{label}-", dir=os.environ.get("MIOS_LIVE_OUT")))
        if not os.environ.get("MIOS_LIVE_OUT"):
            # Only a probe made inside a caller-supplied MIOS_LIVE_OUT is kept.
            self.addCleanup(shutil.rmtree, work, True)
        work.chmod(0o700)
        text = SSOT.read_text()
        text = re.sub(r"(?m)^mobile_short_side_px\s*=\s*\d+", "mobile_short_side_px = 8192", text, count=1)
        text = re.sub(r"(?m)^mobile_max_long_side_px\s*=\s*\d+", "mobile_max_long_side_px = 16384", text, count=1)
        vendor = work / "mios.toml"
        vendor.write_text(text)
        nested = Nested(work, vendor, launcher)
        try:
            env = dict({k: v for k, v in os.environ.items() if k not in ("DISPLAY", "MIOS_TOML")}, **nested.env)
            hy = lambda *a: run(["hyprctl", *a], env=env, timeout=20)
            mobile = None
            for _ in range(40):
                mf = nested.dir / "mios-mobile-outputs.json"
                if mf.is_file():
                    try:
                        mobile = any(o.get("mobile") for o in (json.loads(mf.read_text()).get("outputs") or {}).values())
                        break
                    except ValueError:
                        pass
                time.sleep(0.25)
            cls = self.ssot_class()
            hy("eval", f"hl.dispatch(hl.dsp.exec_cmd('alacritty --class {cls} --title \\'ShaderGlass (mobile probe)\\' -e sleep 60'))")
            c = None
            for _ in range(80):
                c = next((c for c in json.loads(hy("-j", "clients").stdout or "[]") if c["class"] == cls), None)
                if c:
                    break
                time.sleep(0.25)
            time.sleep(0.5)
            c = next((c for c in json.loads(hy("-j", "clients").stdout or "[]") if c["class"] == cls), c)
            out = {"mobile": mobile, "client": c and {k: c[k] for k in ("floating", "pinned", "at", "size", "title")}}
            (work / "result.json").write_text(json.dumps(out, indent=1))
            print(f"OBSERVE [{label}] {out}", flush=True)
            return out
        finally:
            nested.close()

    @staticmethod
    def ssot_class() -> str:
        rx = ssot()["desktop"]["shaderglass"]["window"]["class"]
        m = re.fullmatch(r"\^\(?([A-Za-z0-9_.\\-]+)\)?\$", rx)
        return m.group(1).replace("\\", "")

    def test_the_pane_floats_and_pins_on_a_mobile_output(self) -> None:
        cand = os.environ.get("MIOS_NESTED_LAUNCHER")
        if not cand:
            self.skipTest("set MIOS_NESTED_LAUNCHER to the candidate mios-gen")
        new = self.run_probe(cand, "new")
        self.assertTrue(new["mobile"], f"the test vendor makes the nested output mobile: {new}")
        self.assertTrue(new["client"] and new["client"]["floating"] and new["client"]["pinned"], new)
        old = self.run_probe(os.environ.get("MIOS_NESTED_OLD_LAUNCHER", "/usr/bin/mios-gen"), "old")
        self.assertTrue(old["mobile"], old)
        self.assertFalse(old["client"] and old["client"]["floating"], f"NEGATIVE CONTROL: the old tile rule tiles the pane: {old}")

if __name__ == "__main__":
    unittest.main()
