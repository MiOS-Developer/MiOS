#!/usr/bin/env python3
# AI-hint: Fake Hyprland desktop for tests that run mios-rdp-rfb-bridge as a program: a stateful hyprctl stub (monitor, device and workspace rules, headless create/remove, cursor), a session instance directory with its event socket, and the bridge's start command and display-service client.
# AI-related: tests/test-mios-rdp-bridge.py, tests/test-mios-rdp-native.py, tests/e2e/tier1_coverage/test_t1_display.py, tools/lib/miosd.sh, usr/libexec/mios/mios-rdp-rfb-bridge
import contextlib
import fcntl
import json
import os
import signal
import socket
import subprocess
import sys
import threading
import time
import unittest

ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", ".."))
VOUT = "HEADLESS-MIOS-RDP"

# Everything the bridge knows about Hyprland goes through this program; its state is one JSON file.
HYPRCTL = r"""
import fcntl, json, os, re, sys, time
d = os.environ["FAKE_HYPR_DIR"]
a = sys.argv[1:]
RULE = re.compile(r'hl\.monitor\(\{output = "([^"]+)", mode = "(\d+)x(\d+)(?:@([\d.]+))?", '
                  r'position = "(-?\d+)x(-?\d+)", scale = ([\d.]+), transform = (\d+)\}\)')
DEV = re.compile(r'hl\.device\(\{name = "([^"]+)", output = "([^"]+)"\}\)')
FOCUS = re.compile(r'hl\.dispatch\(hl\.dsp\.focus\(\{monitor = "([^"]+)"\}\)\)')
MOVE = re.compile(r'hl\.dispatch\(hl\.dsp\.cursor\.move\(\{x = (-?\d+), y = (-?\d+)\}\)\)')
lock = open(d + "/lock", "w")
fcntl.flock(lock, fcntl.LOCK_EX)
st = json.load(open(d + "/state.json"))
delay, out = st["delay"], ""
st["calls"].append([time.time(), os.environ.get("HYPRLAND_INSTANCE_SIGNATURE"), os.environ.get("WAYLAND_DISPLAY"), *a])
def apply(name):
    for m in st["mons"]:
        if m["name"] == name and name in st["rules"]:
            m.update(st["rules"][name])
            if name.startswith("HEADLESS-"):
                with open(d + "/size.tmp", "w") as f:
                    f.write("%dx%d" % (m["width"], m["height"]))
                os.replace(d + "/size.tmp", d + "/size")
if a[:1] == ["eval"]:
    st["evals"].append(a[1])
    out = "ok"
    m = RULE.fullmatch(a[1])
    if m:
        st["rules"][m[1]] = {"width": int(m[2]), "height": int(m[3]), "x": int(m[5]), "y": int(m[6]),
                             "scale": float(m[7]), "transform": int(m[8]), "refreshRate": float(m[4] or 60.0)}
        apply(m[1])
    m = DEV.fullmatch(a[1])
    if m:
        st["devices"][m[1]] = m[2]
    m = FOCUS.fullmatch(a[1])
    if m:
        st["focus"] = m[1]
    m = MOVE.fullmatch(a[1])
    if m:
        st["cursor"] = [int(m[1]), int(m[2])]
        st["warps"].append([int(m[1]), int(m[2]), st["focus"]])
elif a == ["-j", "monitors", "all"]:
    out = json.dumps(st["mons"])
elif a == ["cursorpos"]:
    out = "%d, %d" % tuple(st["cursor"])
elif a[:3] == ["output", "create", "headless"]:
    st["mons"].append({"name": a[3], "x": 0, "y": 0, "width": 1920, "height": 1080, "scale": 1.0,
                       "transform": 0, "refreshRate": 60.0, "disabled": False})
    apply(a[3])
    out = "ok"
elif a[:2] == ["output", "remove"]:
    st["mons"] = [m for m in st["mons"] if m["name"] != a[2]]
    out = "ok"
with open(d + "/state.new", "w") as f:
    json.dump(st, f)
os.replace(d + "/state.new", d + "/state.json")
lock.close()
time.sleep(delay)
print(out)
"""


def exe(d: str, name: str, body: str) -> str:
    p = os.path.join(d, name)
    with open(p, "w") as f:
        f.write(f"#!{sys.executable} -I\n" + body)
    os.chmod(p, 0o755)
    return p


def bridge_cmd() -> list:
    """The bridge under test: MIOS_RDP_BRIDGE, or this checkout's miosd."""
    own = os.environ.get("MIOS_RDP_BRIDGE")
    return [own] if own else [os.path.join(ROOT, "tools", "lib", "miosd.sh"), "mios-rdp-rfb-bridge"]


def need_bridge() -> None:
    """Skip, with the command that builds it, when there is no program to test."""
    p = subprocess.run([*bridge_cmd(), "--help"], capture_output=True, text=True, timeout=60)
    if p.returncode == 127:
        raise unittest.SkipTest(p.stderr.strip())


class Desktop:
    """A Hyprland session in `d`: monitors HDMI-A-1 (144 Hz, primary) and whatever the bridge creates."""

    def __init__(self, d: str, session: bool = True):
        self.d = d
        self.procs: list = []
        self.socks: list = []
        self.conns: list = []
        exe(d, "hyprctl", HYPRCTL)
        exe(d, "journalctl", "")  # never the real xrdp journal
        with open(os.path.join(d, "state.json"), "w") as f:
            json.dump({"mons": [{"name": "HDMI-A-1", "x": 0, "y": 0, "width": 1920, "height": 1080, "scale": 1.0,
                                 "transform": 0, "refreshRate": 144.0, "disabled": False}],
                       "rules": {}, "devices": {}, "evals": [], "warps": [], "calls": [], "focus": "",
                       "cursor": [900, 500], "delay": 0}, f)
        self.env = {"PATH": d + ":/usr/bin:/bin", "FAKE_HYPR_DIR": d, "HOME": d, "LANG": "C.UTF-8"}
        # The bridge must be the miosd that need_bridge() found.
        self.env.update({k: os.environ[k] for k in ("MIOS_MIOSD_BIN", "MIOS_NATIVE_BIN_DIR") if k in os.environ})
        if session:
            self.instance("session", "wayland-1")

    def instance(self, sig: str, display: str, nested: bool = False, age: float = 0) -> None:
        env = {"PATH": "/usr/bin:/bin"}
        if nested:
            env["WAYLAND_DISPLAY"] = "wayland-1"
        p = subprocess.Popen(["sleep", "600"], env=env, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL)
        self.procs.append(p)
        # The bridge reads /proc/<pid>/environ. Until the child has exec'd, that is still this test
        # runner's environment, so wait for the exec (cmdline is then sleep's).
        deadline = time.monotonic() + 5
        while not self._exec_done(p.pid):
            if time.monotonic() > deadline:
                raise AssertionError(f"sleep (pid {p.pid}) never exec'd")
            time.sleep(0.001)
        inst = os.path.join(self.d, "hypr", sig)
        os.makedirs(inst)
        lock = os.path.join(inst, "hyprland.lock")
        with open(lock, "w") as f:
            f.write(f"{p.pid}\n{display}\n")
        os.utime(lock, (time.time() - age, time.time() - age))
        sk = socket.socket(socket.AF_UNIX)  # mios-rdp checks for a real socket (-S)
        sk.bind(os.path.join(self.d, display))
        self.socks.append(sk)

    @staticmethod
    def _exec_done(pid: int) -> bool:
        try:
            with open(f"/proc/{pid}/cmdline", "rb") as f:
                return f.read().split(b"\0", 1)[0] == b"sleep"
        except OSError:
            return False

    def open_events(self, sig: str = "session") -> None:
        """Serve the instance's event socket; without this the bridge finds none."""
        srv = socket.socket(socket.AF_UNIX)
        srv.bind(os.path.join(self.d, "hypr", sig, ".socket2.sock"))
        srv.listen(4)
        self.socks.append(srv)

        def accept():
            while True:
                try:
                    self.conns.append(srv.accept()[0])
                except OSError:
                    return
        threading.Thread(target=accept, daemon=True).start()

    def send_event(self, line: str) -> None:
        for c in list(self.conns):
            with contextlib.suppress(OSError):
                c.sendall((line + "\n").encode())

    def close(self) -> None:
        for s in self.socks + self.conns:
            with contextlib.suppress(OSError):
                s.shutdown(socket.SHUT_RDWR)
            s.close()
        for p in self.procs:
            p.kill()
            p.wait()

    @contextlib.contextmanager
    def edit(self):
        with open(os.path.join(self.d, "lock"), "w") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            path = os.path.join(self.d, "state.json")
            with open(path) as f:
                st = json.load(f)
            yield st
            with open(path + ".edit", "w") as f:
                json.dump(st, f)
            os.replace(path + ".edit", path)

    def __getattr__(self, name):  # .evals, .warps, .devices, .calls, .mons as they are now
        if name not in ("evals", "warps", "devices", "calls", "mons"):
            raise AttributeError(name)
        with open(os.path.join(self.d, "state.json")) as f:
            return json.load(f)[name]

    def monitor(self, name: str):
        return next((m for m in self.mons if m["name"] == name), None)

    def set(self, **kw) -> None:
        with self.edit() as st:
            st.update(kw)

    def config_reload(self, name: str) -> None:
        """What a Hyprland config reload did to the bridge's output: its runtime rule is gone and the
        projection's catch-all ("preferred, auto, 1") puts it right of the layout at 1920x1080."""
        with self.edit() as st:
            st["rules"].pop(name, None)
            m = next(m for m in st["mons"] if m["name"] == name)
            m.update(width=1920, height=1080, scale=1.0, x=1920, y=0, transform=0, refreshRate=60.0)
            size = os.path.join(self.d, "size")
            with open(size + ".edit", "w") as f:
                f.write("1920x1080")
            os.replace(size + ".edit", size)


class Program:
    """The running bridge, its log lines collected from stderr."""

    def __init__(self, cfg: dict, env: dict, *args: str):
        path = os.path.join(cfg["runtime_dir"], "bridge.json")
        with open(path, "w") as f:
            json.dump(cfg, f)
        self.p = subprocess.Popen([*bridge_cmd(), *args, "--config", path], env=env, stdin=subprocess.PIPE,
                                  stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        self.logs: list = []
        self.reader = threading.Thread(target=lambda: self.logs.extend(iter(self.p.stderr.readline, "")), daemon=True)
        self.reader.start()

    def _collect(self) -> None:
        self.p.wait(20)
        self.reader.join(5)
        with contextlib.suppress(BrokenPipeError):
            self.p.stdin.close()
        self.p.stdout.close()
        self.p.stderr.close()

    def stop(self) -> int:
        """SIGTERM, as its unit does."""
        if self.p.poll() is None:
            self.p.send_signal(signal.SIGTERM)
        try:
            self._collect()
        except subprocess.TimeoutExpired:
            self.p.kill()
            self._collect()
        return self.p.returncode


class DisplayService(Program):
    """`--display-service`: one JSON request per line, the reply carries its id, events have none."""

    def __init__(self, cfg: dict, env: dict):
        super().__init__(cfg, env, "--display-service")
        self.events: list = []
        self.sent = 0

    def call(self, op: str, **kw) -> dict:
        self.sent += 1
        with contextlib.suppress(BrokenPipeError):  # the read below reports a service that is gone
            self.p.stdin.write(json.dumps({**kw, "op": op, "id": self.sent}) + "\n")
            self.p.stdin.flush()
        while True:
            line = self.p.stdout.readline()
            if not line:
                self.reader.join(5)
                raise AssertionError("the display service ended: " + "".join(self.logs))
            doc = json.loads(line)
            if doc.get("id") == self.sent:
                del doc["id"]
                return doc
            self.events.append(doc)


def until(cond, timeout: float = 8.0) -> None:
    t0 = time.monotonic()
    while not cond():
        if time.monotonic() - t0 > timeout:
            raise AssertionError("condition not reached")
        time.sleep(0.02)
