#!/usr/bin/env python3
# AI-hint: Tests that run mios-rdp-rfb-bridge as a program between a fake xrdp and a fake wayvnc, with a stateful fake hyprctl (tests/fixtures/mios-rdp/fakehypr.py): client input reaches wayvnc verbatim and an unknown message type ends the session, one cursor hand-back at detach and only when the remote client moved it, frames keep flowing while hyprctl is slow, resizes/rotations/scale changes keep the xrdp connection at 90 Hz and never touch the primary output, wayvnc < 0.10 keeps scale 1, a wayvnc crash mid-update is recovered (negative control: wayvnc_restarts = 0 ends the session), the pointer drawn into the frames on a scaled output, a Hyprland config reload re-placing the output (negative: no event = stays displaced), adaptive refresh pacing 90 -> 30 -> 90 (negative control: fixed), a nested Hyprland never captured, and the log lines for unusable [remote.rdp] rates/pacing or a missing primary output. Also the access/firewall side of mios-rdp: only allowed_users are admitted (default the operator), the upgrade scrub removes stale 3389/3390/5900-5999 openings from every zone while keeping the tailnet zone's mios-rdp service (fake firewall-cmd), mios-grd-setup opens no ports and is preset-disabled, bridge-config's wayvnc arguments. The bridge's pure rules (framing, resync, placement, scale, pacer levels) are Rust tests of port::mios_rdp_rfb_bridge. Opt-in live HEADLESS-MIOS-SCALETEST reapply check: MIOS_RDP_LIVE_SCALETEST=1. MIOS_RDP_BRIDGE / MIOS_RDP / MIOS_RDP_TEST_ROOT point the suite at other copies.
# AI-related: /usr/libexec/mios/mios-rdp-rfb-bridge, /usr/libexec/mios/mios-rdp, /usr/libexec/mios-grd-setup, /usr/lib/systemd/system-preset/90-mios.preset, automation/45-firewall.sh, /usr/share/mios/mios.toml [remote.rdp]
from __future__ import annotations

import json
import os
import re
import shutil
import socket
import struct
import subprocess
import tempfile
import threading
import sys
import time
import unittest

sys.dont_write_bytecode = True
_ROOT = os.environ.get("MIOS_RDP_TEST_ROOT") or os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))

sys.path.append(os.path.join(os.path.dirname(os.path.abspath(__file__)), "fixtures", "mios-rdp"))
from fakehypr import VOUT, Desktop, DisplayService, Program, exe as _exe, need_bridge, until  # noqa: E402


def ptr(mask: int, x: int, y: int) -> bytes:
    return struct.pack(">BBhh", 5, mask, x, y)


def key(down: int, sym: int) -> bytes:
    return struct.pack(">BBxxI", 4, down, sym)


def fbreq(x: int, y: int, w: int, h: int) -> bytes:
    return struct.pack(">BBHHHH", 3, 1, x, y, w, h)


# ---------------------------------------------------------------- access + firewall (mios-rdp)

_RDP = os.environ.get("MIOS_RDP") or os.path.join(_ROOT, "usr", "libexec", "mios", "mios-rdp")


def _read(path: str) -> str:
    with open(path) as f:
        return f.read()

FAKE_FW = r"""#!/usr/bin/env python3
import json, os, sys
P = os.environ["FAKE_FW_STATE"]
st = json.load(open(P))
a = [x for x in sys.argv[1:] if x != "--permanent"]
st["log"].append(a)
def kv(pfx):
    for x in a:
        if x.startswith(pfx + "="):
            return x.split("=", 1)[1]
    return None
def save(rc=0, out=None):
    with open(P + ".new", "w") as f:
        json.dump(st, f)
    os.replace(P + ".new", P)
    if out is not None:
        print(out)
    sys.exit(rc)
if a == ["--state"]: save()
if a == ["--reload"]: save()
if a == ["--get-services"]: save(out=" ".join(st["services"]))
if a == ["--get-zones"]: save(out=" ".join(st["zones"]))
if a == ["--get-default-zone"]: save(out=st["default"])
if kv("--get-zone-of-interface"):
    z = st["iface"].get(kv("--get-zone-of-interface"))
    save(0 if z else 2, z or "no zone")
if kv("--new-service"):
    st["services"].setdefault(kv("--new-service"), []); save()
svc = kv("--service")
if svc:
    ports = st["services"][svc]
    if "--get-ports" in a: save(out=" ".join(ports))
    if kv("--add-port"): ports.append(kv("--add-port"))
    if kv("--remove-port") and kv("--remove-port") in ports: ports.remove(kv("--remove-port"))
    save()
z = kv("--zone")
if z:
    zz = st["zones"][z]
    if "--list-rich-rules" in a: save(out="\n".join(zz["rich"]))
    if "--list-ports" in a: save(out=" ".join(zz["ports"]))
    if "--list-services" in a: save(out=" ".join(zz["services"]))
    if kv("--query-port"): save(0 if kv("--query-port") in zz["ports"] else 1)
    for key, fld in (("--remove-service", "services"), ("--remove-port", "ports"), ("--remove-rich-rule", "rich")):
        v = kv(key)
        if v is not None:
            if v not in zz[fld]: save(1)
            zz[fld].remove(v); save()
    for key, fld in (("--add-service", "services"), ("--add-rich-rule", "rich")):
        v = kv(key)
        if v is not None:
            if v not in zz[fld]: zz[fld].append(v)
            save()
save(2)
"""

FAKE_TOML = r"""#!/usr/bin/env python3
import os, sys
if sys.argv[1:2] == ["--section"]:
    print(os.environ["FAKE_RDP_JSON"])
else:
    print(sys.argv[-1])
"""

FAKE_GETENT = r"""#!/usr/bin/env python3
import sys
DB = {"mios": "mios:x:1000:1000::/home/mios:/bin/bash",
      "alice": "alice:x:1001:1001::/home/alice:/bin/bash",
      "root": "root:x:0:0::/root:/bin/bash",
      "toor": "toor:x:0:0::/root:/bin/bash"}
if len(sys.argv) == 3 and sys.argv[1] == "passwd" and sys.argv[2] in DB:
    print(DB[sys.argv[2]]); sys.exit(0)
sys.exit(2)
"""


def _bin(d: str, name: str, body: str) -> None:
    p = os.path.join(d, name)
    with open(p, "w") as f:
        f.write(body)
    os.chmod(p, 0o755)


class _FakeEnv(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="mios-rdp-test-")
        self.bin = os.path.join(self.tmp, "bin")
        os.mkdir(self.bin)
        _bin(self.bin, "firewall-cmd", FAKE_FW)
        _bin(self.bin, "mios-toml-get", FAKE_TOML)
        _bin(self.bin, "getent", FAKE_GETENT)
        for name in ("groupadd", "gpasswd"):   # `firewall` sets the sign-in group: never the test machine's own
            _bin(self.bin, name, "#!/bin/sh\nexit 0\n")
        # Bare metal, so the WSL-host opening stays out of these suites (test-mios-rdp-gnome.py covers it).
        _bin(self.bin, "systemd-detect-virt", "#!/bin/sh\necho none\nexit 1\n")

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def env(self, **extra):
        # MIOS_GRD_DAEMON absent: [remote.gnome] has no daemon here, so only mios-rdp is opened.
        e = {"PATH": self.bin + ":/usr/bin:/bin", "MIOS_TOML_GET": os.path.join(self.bin, "mios-toml-get"),
             "MIOS_PORTS_RDP": "8300", "MIOS_PORTS_RDP_GNOME": "8340",
             "MIOS_GRD_DAEMON": os.path.join(self.tmp, "no-grd-daemon"), "HOME": self.tmp, "LANG": "C"}
        e.update(extra)
        return e


class TestFirewallScrub(_FakeEnv):
    RICH_PUBLIC = 'rule family="ipv4" source address="100.64.0.0/10" service name="mios-rdp" accept'

    def _run(self, zones, cfg=None):
        state = {"default": "public", "iface": {"tailscale0": "FedoraServer"},
                 "services": {"ssh": [], "mios-rdp": ["3389/tcp"]}, "zones": zones, "log": []}
        sp = os.path.join(self.tmp, "fw.json")
        with open(sp, "w") as f:
            json.dump(state, f)
        cfg = cfg or {"enabled": True}
        r = subprocess.run(["bash", _RDP, "firewall"], capture_output=True, text=True, timeout=60,
                           env=self.env(FAKE_FW_STATE=sp, FAKE_RDP_JSON=json.dumps(cfg)))
        self.assertEqual(r.returncode, 0, r.stderr)
        return json.loads(_read(sp)), r.stderr

    @staticmethod
    def _z(ports=(), services=(), rich=()):
        return {"ports": list(ports), "services": list(services), "rich": list(rich)}

    def test_positive_tailnet_zone_keeps_only_mios_rdp_service(self):
        st, err = self._run({"public": self._z(services=["ssh"]), "FedoraServer": self._z(services=["ssh"])})
        self.assertEqual(st["services"]["mios-rdp"], ["8300/tcp"])
        self.assertIn("mios-rdp", st["zones"]["FedoraServer"]["services"])
        self.assertNotIn("mios-rdp", st["zones"]["public"]["services"])
        self.assertEqual(st["zones"]["public"]["rich"], [])
        self.assertIn("open on: zone FedoraServer", err)

    def test_negative_stale_openings_scrubbed_from_every_zone(self):
        stale = ["3389/tcp", "3390/tcp", "5900-5999/tcp"]
        st, err = self._run({
            "public": self._z(ports=stale + ["22/tcp", "8080/tcp", "8300/tcp"], services=["ssh", "mios-rdp"],
                              rich=[self.RICH_PUBLIC]),
            "FedoraServer": self._z(ports=["3389/tcp", "5900-5999/tcp"], services=["mios-rdp"]),
            "trusted": self._z(ports=["3390/tcp"]),
        })
        for z, zz in st["zones"].items():
            for p in stale + ["8300/tcp"]:
                self.assertNotIn(p, zz["ports"], f"{p} still open in {z}")
        self.assertEqual(st["zones"]["public"]["ports"], ["22/tcp", "8080/tcp"])  # unrelated openings kept
        self.assertEqual(st["zones"]["public"]["rich"], [])
        self.assertEqual(st["zones"]["public"]["services"], ["ssh"])
        self.assertEqual(st["zones"]["FedoraServer"]["services"], ["mios-rdp"])
        self.assertIn("removed stale 3389/tcp from zone public", err)

    def test_negative_disabled_closes_everything(self):
        st, err = self._run({"public": self._z(), "FedoraServer": self._z(services=["mios-rdp"])},
                            cfg={"enabled": False})
        self.assertNotIn("mios-rdp", st["zones"]["FedoraServer"]["services"])
        self.assertIn("closed everywhere", err)


class TestAllowedUsers(_FakeEnv):
    def _admitted(self, users: str) -> tuple[list[str], str]:
        script = ("set -euo pipefail\nlog() { printf '%s\\n' \"$*\" >&2; }\n"
                  + re.search(r"^admitted_users\(\) \{.*?^\}\n", _read(_RDP), re.S | re.M).group(0)
                  + 'OP_USER=mios\nRDP_ALLOWED_USERS="$1"\nadmitted_users\n')
        r = subprocess.run(["bash", "-c", script, "t", users], capture_output=True, text=True,
                           timeout=30, env=self.env())
        self.assertEqual(r.returncode, 0, r.stderr)
        return r.stdout.split(), r.stderr

    def test_positive_default_is_operator_only(self):
        self.assertEqual(self._admitted("")[0], ["mios"])

    def test_positive_listed_user_admitted(self):
        self.assertEqual(self._admitted("alice mios")[0], ["alice", "mios"])

    def test_negative_root_unknown_and_malformed_rejected(self):
        got, err = self._admitted("root toor ghost 'x;rm' Alice")
        self.assertEqual(got, ["mios"])  # nothing valid -> falls back to the operator, never empty/open
        self.assertIn("root is never admitted", err)
        self.assertIn("'ghost' is not an account", err)

    def test_render_logs_admitted_and_sesman_group_check(self):
        src = _read(_RDP)
        self.assertIn("AlwaysGroupCheck=true", src)
        self.assertIn("TerminalServerUsers=${ALLOWED_GROUP}", src)
        self.assertIn("admitted: ${ADMITTED}", src)


class TestStaticSurfaces(unittest.TestCase):
    @staticmethod
    def _code(path: str) -> list[str]:
        return [l for l in _read(path).splitlines() if l.strip() and not l.lstrip().startswith("#")]

    def test_grd_setup_opens_no_ports(self):
        code = self._code(os.path.join(_ROOT, "usr", "libexec", "mios-grd-setup"))
        self.assertTrue(any("set-tls-key" in l for l in code))  # positive: still does its TLS job
        self.assertFalse([l for l in code if "firewall-cmd" in l])  # negative: no 3389/8080 opening
        self.assertTrue(any("remote.rdp enabled" in l for l in code))

    def test_grd_setup_preset_disabled(self):
        lines = self._code(os.path.join(_ROOT, "usr", "lib", "systemd", "system-preset", "90-mios.preset"))
        self.assertIn("disable mios-grd-setup.service", lines)
        self.assertNotIn("enable mios-grd-setup.service", lines)
        tgt = _read(os.path.join(_ROOT, "usr", "lib", "systemd", "system", "mios-firstboot.target"))
        self.assertNotIn("mios-grd-setup", re.search(r"^Wants=.*$", tgt, re.M).group(0))

    def test_45_firewall_never_opens_rdp_or_vnc(self):
        code = self._code(os.path.join(_ROOT, "automation", "45-firewall.sh"))
        bad = [l for l in code if "firewall-cmd" in l and re.search(r"RDP|3389|3390|59\d\d", l)]
        self.assertEqual(bad, [])
        # No plain opening at all any more: [firewall] is opened tailnet only (miosd firewall-ports, services-firewall).
        self.assertFalse([l for l in code if "firewall-cmd" in l or "mios-firewall-init" in l])

    def test_ssot_defaults(self):
        import tomllib
        with open(os.path.join(_ROOT, "usr", "share", "mios", "mios.toml"), "rb") as f:
            r = tomllib.load(f)["remote"]["rdp"]
        self.assertEqual(r["allowed_users"], [])
        self.assertEqual(r["allowed_group"], "")
        self.assertEqual(sorted(r["stale_ports"]), ["3389/tcp", "3390/tcp", "5900-5999/tcp"])
        self.assertEqual(r["virtual_attach"], "below-center")  # remote displays attach under the primary
        self.assertNotIn("virtual_position", r)  # old right-of-layout / far-away placement removed
        self.assertNotIn("far_gap_px", r)
        self.assertIs(r["output_scale"], True)
        self.assertEqual(r["wayvnc_binary"], "auto")
        # Operator 2026-10-16: target 90 Hz, never capped at 30; dmabuf capture (no CPU readback on
        # Hyprland's loop); delivered-FPS counter on.
        self.assertEqual(r["target_hz"], 90)
        self.assertNotIn("max_fps", r)
        self.assertIs(r["capture_dmabuf"], True)
        self.assertEqual(r["render_cursor"], "auto")
        self.assertGreater(r["stats_seconds"], 0)
        # 2026-10-17: the refresh follows what the client takes (90 when it keeps up), floor 30. Until the
        # staged [remote.rdp] fragment is merged the keys are absent and mios-rdp's defaults (the same
        # values, TestWayvncArgv.test_pacing_keys_reach_the_bridge) apply; once present they must match.
        self.assertEqual(r.get("refresh_pacing", "adaptive"), "adaptive")
        self.assertEqual(r.get("min_hz", 30), 30)
        self.assertLessEqual(r.get("min_hz", 30), r["target_hz"])



# ---------------------------------------------------------------- the running bridge

# Policy stand-in for `mios-gen display-scale`: phone modes -> 2.5, anything else -> 1.
FAKE_POLICY = r"""
import json, sys
a = sys.argv[1:]
w, h = int(a[a.index("--width") + 1]), int(a[a.index("--height") + 1])
s = 2.5 if sorted((w, h)) == [1100, 2080] else 1.0
print(json.dumps({"version": 1, "scale": s, "logical_width": round(w / s), "logical_height": round(h / s),
                  "mobile": s > 1, "source": "dpi-hint" if "--dpi" in a else "fallback-handheld"}))
"""

# RFB 3.8 server standing in for wayvnc: ServerInit from the size file, a 4x4 raw rect per update
# request (plus an ExtendedDesktopSize rect whenever the size file changed). If <dir>/crash exists
# when an update is requested, it sends HALF of a 2-rect update and dies (like 0.9.1's fatal
# cursor-capture exit in the middle of a frame).
FAKE_WAYVNC = r"""
import os, socket, struct, sys, time
d = os.environ["FAKE_HYPR_DIR"]
if sys.argv[1:] == ["--version"]:
    print("wayvnc:", open(d + "/version").read())
    sys.exit(0)
sock = sys.argv[-1]
n = len(os.listdir(d + "/starts")) + 1
open(f"{d}/starts/{n}", "w").close()
with open(f"{d}/argv-{n}", "w") as f:
    f.write("\n".join(sys.argv[1:]))
def size():
    w, h = open(d + "/size").read().split("x")
    return int(w), int(h)
srv = socket.socket(socket.AF_UNIX)
srv.bind(sock)
srv.listen(1)
c, _ = srv.accept()
def rd(k):
    b = b""
    while len(b) < k:
        x = c.recv(k - len(b))
        if not x:
            sys.exit(0)
        b += x
    return b
c.sendall(b"RFB 003.008\n"); rd(12)
c.sendall(b"\x01\x01"); rd(1); c.sendall(struct.pack(">I", 0)); rd(1)
cur = size()
pf = struct.pack(">BBBBHHHBBB3x", 32, 24, 0, 1, 255, 255, 255, 16, 8, 0)
c.sendall(struct.pack(">HH", *cur) + pf + struct.pack(">I", 4) + b"fake")
FIX = {0: 20, 3: 10, 4: 8, 5: 6}
while True:
    t = rd(1)[0]
    if t in FIX:
        body = rd(FIX[t] - 1)
    elif t == 2:
        hdr = rd(3); k = struct.unpack(">H", hdr[1:3])[0]; encs = rd(4 * k)
        with open(f"{d}/enc-{n}", "wb") as f:
            f.write(encs)
        continue
    elif t == 6:
        hdr = rd(7); rd(struct.unpack(">I", hdr[3:7])[0]); continue
    else:
        sys.exit(9)
    if t in (4, 5):
        with open(f"{d}/input-{n}", "ab") as f:  # the client's keys and pointer, as the bridge passed them on
            f.write(bytes([t]) + body)
    if t != 3:
        continue
    time.sleep(0.01)
    if os.path.exists(d + "/stall"):
        os.unlink(d + "/stall")
        time.sleep(0.6)
    if os.path.exists(d + "/crash"):
        os.unlink(d + "/crash")
        c.sendall(struct.pack(">BxH", 0, 2) + struct.pack(">HHHHi", 0, 0, 4, 4, 0) + bytes(20))
        os._exit(3)
    rects = []
    new = size()
    if new != cur:
        cur = new
        rects.append(struct.pack(">HHHHi", 0, 0, cur[0], cur[1], -308) + struct.pack(">B3x", 1)
                     + struct.pack(">IHHHHI", 0, 0, 0, cur[0], cur[1], 0))
    rects.append(struct.pack(">HHHHi", 0, 0, 4, 4, 0) + bytes(64))
    c.sendall(struct.pack(">BxH", 0, len(rects)) + b"".join(rects))
"""


class XrdpClient:
    """The xrdp side (RFB 3.3, libvnc's message set), parsing every server message strictly: a
    rect outside the framebuffer or an unknown encoding is an error (xrdp drops the session)."""

    def __init__(self, sock_path):
        self.sock = socket.socket(socket.AF_UNIX)
        self.sock.settimeout(15)
        self.lock = threading.Lock()
        self.sock.connect(sock_path)
        self.fb = (0, 0)
        self.frames = 0
        self.at: list = []  # arrival time of every frame
        self.eds: list = []
        self.error = ""
        self.closed = False
        self.delay = 0.0  # seconds between an update and the next request (a client slower than the display)
        self._handshake()
        self.reader = threading.Thread(target=self._run, daemon=True)
        self.reader.start()

    def _read(self, n):
        b = b""
        while len(b) < n:
            x = self.sock.recv(n - len(b))
            if not x:
                raise ConnectionError("closed")
            b += x
        return b

    def send(self, data, piece=None):
        """A whole message, or several, in writes of `piece` bytes."""
        with self.lock:
            for i in range(0, len(data), piece or len(data)):
                if i:
                    time.sleep(0.005)
                self.sock.sendall(data[i:i + (piece or len(data))])

    def _handshake(self):
        assert self._read(12) == b"RFB 003.003\n"
        self.send(b"RFB 003.003\n")
        assert struct.unpack(">I", self._read(4))[0] == 1
        self.send(b"\x01")
        w, h = struct.unpack(">HH", self._read(4))
        self._read(16)
        self._read(struct.unpack(">I", self._read(4))[0])
        self.fb = (w, h)
        pf = struct.pack(">BBBBHHHBBB3x", 32, 24, 0, 1, 255, 255, 255, 16, 8, 0)
        encs = [0, 1, -239, -223, -308]
        self.send(struct.pack(">B3x", 0) + pf
                  + struct.pack(">BxH", 2, len(encs)) + b"".join(struct.pack(">i", e) for e in encs)
                  + fbreq(0, 0, w, h))

    def set_size(self, w, h):
        self.send(struct.pack(">BxHHBx", 251, w, h, 1) + struct.pack(">IHHHHI", 1, 0, 0, w, h, 0))

    def _run(self):
        try:
            while True:
                t = self._read(1)[0]
                if t != 0:
                    self.error = f"server message type {t}"
                    return
                n = struct.unpack(">xH", self._read(3))[0]
                for _ in range(n):
                    x, y, w, h, enc = struct.unpack(">HHHHi", self._read(12))
                    if enc == -308:
                        ns = self._read(4)[0]
                        self._read(16 * ns)
                        self.fb = (w, h)
                        self.eds.append((x, y, w, h))
                        continue
                    if enc == -223:
                        self.fb = (w, h)
                        continue
                    if x + w > self.fb[0] or y + h > self.fb[1] or not w or not h:
                        self.error = f"rect {x},{y} {w}x{h} outside {self.fb}"
                        return
                    if enc == 0:
                        self._read(w * h * 4)
                    elif enc == 1:
                        self._read(4)
                    elif enc == -239:
                        self._read(w * h * 4 + ((w + 7) // 8) * h)
                    else:
                        self.error = f"encoding {enc}"
                        return
                self.frames += 1
                self.at.append(time.monotonic())
                if self.delay:
                    time.sleep(self.delay)
                self.send(fbreq(0, 0, *self.fb))
        except OSError:  # a reset or closed connection, ConnectionError included
            self.closed = True

    def close(self):
        try:
            self.sock.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass
        self.reader.join(5)
        self.sock.close()


class _Live(unittest.TestCase):
    """The program end to end: fake xrdp <-> bridge <-> fake wayvnc, with a stateful fake hyprctl."""

    VERSION = "v0.11-dev-b286ab9 (HEAD)"

    @classmethod
    def setUpClass(cls):
        need_bridge()

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="mios-rdp-bridge-")
        self.addCleanup(shutil.rmtree, self.tmp, True)
        os.mkdir(os.path.join(self.tmp, "starts"))
        with open(os.path.join(self.tmp, "version"), "w") as f:
            f.write(self.VERSION)
        self.hypr = Desktop(self.tmp)
        self.addCleanup(self.hypr.close)
        self.policy = _exe(self.tmp, "mios-gen", FAKE_POLICY)
        self.wayvnc = _exe(self.tmp, "wayvnc", FAKE_WAYVNC)
        self.logs: list = []

    def cfg(self, **kw):
        c = {"runtime_dir": self.tmp, "mode": "virtual", "virtual_output": VOUT, "linger_seconds": 0,
             "keep_virtual_output": True, "vnc_sock": os.path.join(self.tmp, "w.sock"),
             "listen": os.path.join(self.tmp, "rfb.sock"),
             "wayvnc_argv": [self.wayvnc], "display_scale_cmd": self.policy, "scale_dpi_hint": False,
             "output_scale": True, "virtual_attach": "below-center", "primary_output": "HDMI-A-1",
             "virtual_initial_mode": "1280x720", "virtual_workspace": ""}
        c.update(kw)
        return c

    def starts(self):
        return len(os.listdir(os.path.join(self.tmp, "starts")))

    def file(self, name):
        with open(os.path.join(self.tmp, name), "rb") as f:
            return f.read()

    def logged(self, text):
        return any(text in line for line in self.logs)

    def run_session(self, cfg, script):
        p = Program(cfg, self.hypr.env)
        self.logs = p.logs
        try:
            until(lambda: self.logged("listening on") or p.p.poll() is not None)  # its path exists before it accepts
            cl = XrdpClient(cfg["listen"])
            try:
                script(cl)
            finally:
                cl.close()
            until(lambda: self.logged("client detached"), 15)
        except Exception as e:
            raise AssertionError(f"{e!r}\n{''.join(p.logs)}") from e
        finally:
            rc = p.stop()
        self.assertEqual(rc, 0)
        self.assertFalse(os.path.exists(cfg["listen"]))
        return cl

    def vout(self):
        return self.hypr.monitor(VOUT)


class TestClientInput(_Live):
    def test_positive_input_forwarded_verbatim_across_split_writes(self):
        data = key(1, 0x61) + key(0, 0x61) + ptr(0, 10, 10) + ptr(1, 10, 10) + ptr(0, 11, 11) + ptr(0, 50, 60)

        def script(cl):
            cl.send(data)
            until(lambda: os.path.exists(os.path.join(self.tmp, "input-1")) and self.file("input-1") == data)
            cl.send(data, piece=3)
            until(lambda: self.file("input-1") == data * 2)

        self.assertEqual(self.run_session(self.cfg(), script).error, "")

    def test_negative_unknown_type_ends_the_session_instead_of_resyncing(self):
        good = key(1, 0x61)
        bogus = bytes([0x7F, 4, 0, 0, 0, 0, 0, 0x61])  # would resync as a KeyEvent after one byte

        def script(cl):
            until(lambda: cl.frames >= 2)
            cl.send(good)
            until(lambda: os.path.exists(os.path.join(self.tmp, "input-1")))
            cl.send(bogus + key(0, 0x61))
            until(lambda: cl.closed)

        self.run_session(self.cfg(), script)
        self.assertEqual(self.file("input-1"), good)  # nothing after the unknown byte reached wayvnc
        self.assertTrue(self.logged("unknown client message type 127"))


class TestCursorHandBack(_Live):
    """One seat, one pointer: no warp while the client works, one hand-back at detach."""

    def _session(self, events, cursor_at_detach):
        def script(cl):
            cl.send(events)
            until(lambda: os.path.exists(os.path.join(self.tmp, "input-1")) and self.file("input-1") == events)
            self.during = self.hypr.warps
            self.hypr.set(cursor=cursor_at_detach)

        self.run_session(self.cfg(), script)
        return self.during, self.hypr.warps

    def test_positive_one_handback_at_detach_never_per_event(self):
        during, after = self._session(b"".join(ptr(m, 100, 100) for m in (1, 0, 0, 1, 0, 0, 0)), [900, 1300])
        self.assertEqual(during, [])  # no warp on any release or hover
        self.assertEqual(after, [[900, 500, "HDMI-A-1"]])  # exactly one, at detach

    def test_negative_no_handback_when_operator_already_took_cursor_back(self):
        self.assertEqual(self._session(ptr(1, 1, 1) + ptr(0, 1, 1), [10, 10]), ([], []))

    def test_negative_no_handback_without_remote_pointer_input(self):
        self.assertEqual(self._session(key(1, 0x61) + key(0, 0x61), [900, 1300]), ([], []))


class TestRelayNeverBlocks(_Live):
    """A slow hyprctl (0.6 s per call) must not stall the frames."""

    DELAY = 0.6

    def _max_gap(self, cause):
        def script(cl):
            until(lambda: cl.frames >= 3)
            start = len(cl.at)
            cause(cl)
            until(lambda: len(cl.at) > start + 3)
            self.gap = max(b - a for a, b in zip(cl.at[start - 1:], cl.at[start:]))

        self.assertEqual(self.run_session(self.cfg(), script).error, "")
        return self.gap

    def test_positive_frames_flow_while_hyprctl_is_slow(self):
        def resize(cl):
            before = len(self.hypr.calls)
            self.hypr.set(delay=self.DELAY)
            cl.set_size(1100, 2080)
            until(lambda: len(self.hypr.calls) >= before + 5, 15)
            self.hypr.set(delay=0)
            until(lambda: self.logged("now 1100x2080"))

        gap = self._max_gap(resize)
        self.assertLess(gap, 0.25, f"frames stalled {gap:.2f}s")

    def test_negative_control_detector_sees_a_stall(self):
        def stall(_cl):
            open(os.path.join(self.tmp, "stall"), "w").close()
            until(lambda: not os.path.exists(os.path.join(self.tmp, "stall")))

        self.assertGreater(self._max_gap(stall), self.DELAY * 0.8)


class TestResizeKeepsConnection(_Live):
    def test_positive_resize_rotation_scale_keep_xrdp_connected(self):
        def script(cl):
            until(lambda: cl.frames >= 3)
            self.assertEqual(self.vout()["y"], 1080)  # created below the primary already
            cl.set_size(1100, 2080)
            until(lambda: cl.fb == (1100, 2080) and self.vout()["scale"] == 2.5)
            until(lambda: (self.vout()["x"], self.vout()["y"]) == (740, 1080))
            f = cl.frames
            until(lambda: cl.frames >= f + 3)
            cl.set_size(2080, 1100)  # rotation
            until(lambda: cl.fb == (2080, 1100) and self.vout()["width"] == 2080)
            until(lambda: (self.vout()["x"], self.vout()["y"]) == ((1920 - 832) // 2, 1080))
            f = cl.frames
            until(lambda: cl.frames >= f + 3)
            self.assertFalse(cl.closed)
            self.assertEqual(cl.error, "")

        cl = self.run_session(self.cfg(), script)
        self.assertEqual(cl.error, "")
        self.assertEqual(self.starts(), 1)  # no wayvnc restart needed for a resize
        self.assertIn((1, 0, 1100, 2080), cl.eds)  # SetDesktopSize answered (reason 1, status 0)
        self.assertIn((1, 0, 2080, 1100), cl.eds)
        self.assertEqual(self.hypr.monitor("HDMI-A-1")["x"], 0)
        evals = self.hypr.evals
        self.assertFalse([e for e in evals if "HDMI-A-1" in e])  # primary never touched
        # No target_hz in the config: 90 Hz from the first rule on, never the legacy 30 or 60.
        self.assertTrue([e for e in evals if "hl.monitor(" in e])
        self.assertTrue(all("@90" in e for e in evals if "hl.monitor(" in e), evals)


class TestOldWayvnc(_Live):
    VERSION = "0.9.1"

    def test_negative_old_wayvnc_keeps_scale_one(self):
        def script(cl):
            until(lambda: cl.frames >= 2)
            cl.set_size(1100, 2080)
            until(lambda: cl.fb == (1100, 2080) and self.vout()["width"] == 1100)
            until(lambda: self.logged("now 1100x2080"))

        self.run_session(self.cfg(), script)
        self.assertEqual(self.vout()["scale"], 1.0)
        self.assertEqual((self.vout()["x"], self.vout()["y"]), ((1920 - 1100) // 2, 1080))
        self.assertTrue(self.logged("exits on a scaled output"))


class TestWayvncCrashRecovered(_Live):
    def test_negative_capture_failure_recovered_not_fatal(self):
        def script(cl):
            cl.set_size(1100, 2080)
            until(lambda: cl.fb == (1100, 2080) and self.vout()["scale"] == 2.5)
            until(lambda: cl.frames >= 3)
            open(os.path.join(self.tmp, "crash"), "w").close()  # wayvnc dies mid-update
            until(lambda: self.starts() == 2)
            f = cl.frames
            until(lambda: cl.frames >= f + 5)  # frames flow again from the new wayvnc
            self.assertFalse(cl.closed)

        cl = self.run_session(self.cfg(render_cursor=False), script)
        self.assertEqual(cl.error, "")  # xrdp never saw a broken or out-of-bounds message
        self.assertEqual(self.starts(), 2)
        self.assertEqual(struct.unpack(">5i", self.file("enc-2")), (0, 1, -239, -223, -308))  # xrdp's SetEncodings replayed
        self.assertTrue(self.logged("wayvnc restarted"))
        self.assertEqual(cl.fb, (1100, 2080))

    def test_negative_control_without_restarts_session_ends(self):
        def script(cl):
            until(lambda: cl.frames >= 3)
            open(os.path.join(self.tmp, "crash"), "w").close()
            until(lambda: cl.closed)

        cl = self.run_session(self.cfg(wayvnc_restarts=0), script)
        self.assertTrue(cl.closed)
        self.assertEqual(self.starts(), 1)
        self.assertTrue(self.logged("ending the session"))


# ---------------------------------------------------------------- pointer on a scaled output

class TestRenderCursorLive(_Live):
    def _script(self, cl):
        until(lambda: cl.frames >= 3 and os.path.exists(os.path.join(self.tmp, "enc-1")))

    def _encodings(self):
        raw = self.file("enc-1")
        return struct.unpack(f">{len(raw) // 4}i", raw)

    def test_positive_scaled_virtual_output_draws_the_pointer(self):
        self.run_session(self.cfg(), self._script)
        self.assertIn(b"--render-cursor", self.file("argv-1").split(b"\n"))
        self.assertEqual(self._encodings(), (0, 1, -223, -308))
        self.assertTrue(self.logged("pointer drawn into the frames"))

    def test_negative_render_cursor_false_keeps_rfb_cursor(self):
        self.run_session(self.cfg(render_cursor=False), self._script)
        self.assertNotIn(b"--render-cursor", self.file("argv-1").split(b"\n"))
        self.assertEqual(self._encodings(), (0, 1, -239, -223, -308))


# ---------------------------------------------------------------- config reload

class TestReloadLive(_Live):
    def _run(self, send_event: bool):
        self.hypr.open_events()
        seen = {}

        def script(cl):
            cl.set_size(1100, 2080)
            until(lambda: cl.fb == (1100, 2080) and self.vout()["scale"] == 2.5)
            until(lambda: (self.vout()["x"], self.vout()["y"]) == (740, 1080))
            until(lambda: len(self.hypr.conns) >= 1 and self.logged("now 1100x2080"))
            self.hypr.config_reload(VOUT)
            n = len(self.hypr.evals)
            if send_event:
                self.hypr.send_event("configreloaded>>")
            time.sleep(1.5)
            v = self.vout()
            seen["after"] = (v["width"], v["height"], v["scale"], v["x"], v["y"])
            seen["evals"] = self.hypr.evals[n:]
            f = cl.frames
            until(lambda: cl.frames >= f + 3)
            seen["fb"] = cl.fb

        cl = self.run_session(self.cfg(reapply_delay_seconds=0.05, virtual_workspace="remote"), script)
        return seen, cl

    def test_positive_reload_re_places_the_phone_and_keeps_xrdp(self):
        seen, cl = self._run(True)
        self.assertEqual(seen["after"], (1100, 2080, 2.5, 740, 1080))
        self.assertEqual(seen["fb"], (1100, 2080))
        self.assertEqual(cl.error, "")
        self.assertFalse(cl.closed and cl.frames < 3)
        self.assertTrue(any("Hyprland config reloaded" in m and "re-applied 1100x2080" in m for m in self.logs))
        self.assertTrue(any('hl.workspace_rule({workspace = "name:remote"' in e for e in seen["evals"]))
        self.assertFalse([e for e in self.hypr.evals if "HDMI-A-1" in e])

    def test_negative_without_the_event_the_phone_stays_displaced(self):
        seen, cl = self._run(False)
        self.assertEqual(seen["after"], (1920, 1080, 1.0, 1920, 0))
        self.assertEqual(seen["evals"], [])


@unittest.skipUnless(os.environ.get("MIOS_RDP_LIVE_SCALETEST") == "1",
                     "live Hyprland check: MIOS_RDP_LIVE_SCALETEST=1 (creates HEADLESS-MIOS-SCALETEST far away)")
class TestReapplyLiveHyprland(unittest.TestCase):
    """Against the running Hyprland: a throwaway HEADLESS-MIOS-SCALETEST far from the layout,
    never the operator's outputs or windows; always removed. CAUTION (observed 2026-10-16, three runs):
    after creating/removing the headless output the seat cursor sat near the primary's centre
    (Hyprland 0.56 appears to warp on headless add/remove), so run it only with the operator's consent."""

    NAME = "HEADLESS-MIOS-SCALETEST"

    @staticmethod
    def ctl(*a):
        return subprocess.run(["hyprctl", *a], capture_output=True, text=True, timeout=5).stdout.strip()

    def monitors(self):
        return json.loads(self.ctl("-j", "monitors", "all"))

    def scaletest(self):
        return next((m for m in self.monitors() if m["name"] == self.NAME), None)

    def test_reapply_restores_a_displaced_scaled_output(self):
        need_bridge()
        tmp = tempfile.mkdtemp(prefix="mios-rdp-scaletest-")
        self.addCleanup(shutil.rmtree, tmp, True)
        rt = os.environ.get("XDG_RUNTIME_DIR", f"/run/user/{os.getuid()}")
        os.symlink(os.path.join(rt, "hypr"), os.path.join(tmp, "hypr"))
        os.symlink(os.path.join(rt, os.environ["WAYLAND_DISPLAY"]), os.path.join(tmp, os.environ["WAYLAND_DISPLAY"]))
        keep = lambda: sorted((m["name"], m["width"], m["height"], m["scale"], m["x"], m["y"], m["transform"])
                              for m in self.monitors() if not m["name"].startswith(self.NAME))
        before = keep()
        self.assertIsNone(self.scaletest(), "a stale SCALETEST output exists")
        ds = DisplayService({"runtime_dir": tmp, "mode": "virtual", "virtual_output": self.NAME, "linger_seconds": 0,
                             "virtual_attach": "20000x20000", "virtual_workspace": "", "virtual_initial_mode": "1280x720",
                             "display_scale_cmd": _exe(tmp, "mios-gen", FAKE_POLICY)},
                            dict(os.environ))
        applied = lambda m: (m["width"], m["height"], round(m["scale"], 3), m["x"], m["y"])
        sibling = self.NAME + "-2"  # its arrival is an event that makes the bridge look at its own output again
        try:
            r = ds.call("attach", width=1100, height=2080)
            self.assertTrue(r["ok"], r)
            until(lambda: applied(self.scaletest()) == (1100, 2080, 2.5, 20000, 20000))
            # displace it the way a reload does (position + mode + scale)
            self.ctl("eval", f'hl.monitor({{output = "{self.NAME}", mode = "1280x720", position = "21000x20000", '
                             'scale = 1.000000, transform = 0})')
            time.sleep(0.5)
            m = self.scaletest()
            self.assertEqual((m["width"], m["x"]), (1280, 21000))  # control: the displacement happened
            self.ctl("eval", f'hl.monitor({{output = "{sibling}", mode = "1280x720", position = "25000x20000", '
                             'scale = 1.000000, transform = 0})')
            self.ctl("output", "create", "headless", sibling)
            until(lambda: applied(self.scaletest()) == (1100, 2080, 2.5, 20000, 20000))
            self.assertAlmostEqual(float(self.scaletest()["refreshRate"]), 90, delta=0.5)  # WxH@target_hz kept
            time.sleep(2)
            self.assertEqual(sum("re-applied" in line for line in ds.logs), 1, ds.logs)  # in place: nothing re-applied
        finally:
            self.ctl("output", "remove", sibling)
            ds.stop()
            self.ctl("output", "remove", self.NAME)
        until(lambda: self.scaletest() is None)
        self.assertEqual(keep(), before)  # HDMI-A-1 and the phone's output untouched


class TestConfigWarnings(unittest.TestCase):
    """What the operator reads in the journal when [remote.rdp] cannot be followed as written."""

    def setUp(self):
        need_bridge()
        self.tmp = tempfile.mkdtemp(prefix="mios-rdp-warn-")
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.hypr = Desktop(self.tmp)
        self.addCleanup(self.hypr.close)

    def service(self, **kw):
        ds = DisplayService({"runtime_dir": self.tmp, "mode": "virtual", "virtual_output": VOUT, "linger_seconds": 0,
                             "primary_output": "HDMI-A-1",
                             "display_scale_cmd": _exe(self.tmp, "mios-gen", FAKE_POLICY), **kw}, self.hypr.env)
        self.addCleanup(ds.stop)
        return ds

    def rates(self, **kw):
        """(target_hz, pacing) the service reports, and its complaints about [remote.rdp]."""
        ds = self.service(**kw)
        r = ds.call("hello")
        ds.stop()
        return (r["target_hz"], r["pacing"]), [m for m in ds.logs if "[remote.rdp]" in m]

    def test_negative_each_invalid_target_hz_is_reported_once(self):
        for bad in (0, -5, 1000, "fast", None):
            with self.subTest(target_hz=bad):
                got, logs = self.rates(target_hz=bad)
                self.assertEqual(got, (90, "adaptive"))
                self.assertEqual(len(logs), 1, logs)
                self.assertIn("invalid [remote.rdp].target_hz", logs[0])
                self.assertIn("using 90", logs[0])
                if bad is not None:  # the operator sees which value was refused
                    self.assertIn(str(bad), logs[0])

    def test_negative_invalid_pacing_and_min_hz_are_reported(self):
        got, logs = self.rates(refresh_pacing="turbo", min_hz="x")
        self.assertEqual(got, (90, "adaptive"))
        self.assertEqual(len(logs), 2, logs)
        invalid, unknown = sorted(logs)
        self.assertRegex(unknown, r"unknown \[remote\.rdp\]\.refresh_pacing .turbo.; using adaptive")
        self.assertRegex(invalid, r"invalid \[remote\.rdp\]\.min_hz .x.; using 30")
        _, logs = self.rates(min_hz=0)
        self.assertEqual(len(logs), 1, logs)
        self.assertIn("invalid [remote.rdp].min_hz 0; using 30", logs[0])

    def test_positive_control_valid_or_absent_values_are_silent(self):
        self.assertEqual(self.rates(), ((90, "adaptive"), []))
        self.assertEqual(self.rates(target_hz=75, refresh_pacing="Fixed", min_hz=45), ((75, "fixed"), []))

    def placed_after(self, ds, op):
        r = ds.call(op, width=1100, height=2080)
        self.assertTrue(r["ok"], r)
        m = self.hypr.monitor(VOUT)
        return m["x"], m["y"]

    def test_negative_a_missing_primary_output_is_reported_once(self):
        ds = self.service(primary_output="DP-9")
        self.assertEqual(self.placed_after(ds, "attach"), (740, 1080))  # below the local output there is
        self.assertEqual(self.placed_after(ds, "layout"), (740, 1080))
        ds.stop()
        logs = [m for m in ds.logs if "enabled local output" in m]
        self.assertEqual(len(logs), 1, ds.logs)
        self.assertIn("DP-9 is not an enabled local output; attaching below HDMI-A-1", logs[0])

    def test_negative_no_local_output_at_all_is_reported_once(self):
        with self.hypr.edit() as st:
            st["mons"][0]["disabled"] = True  # disabled = absent
        ds = self.service()
        self.assertEqual(self.placed_after(ds, "attach"), (0, 0))
        with self.hypr.edit() as st:
            st["mons"] = [m for m in st["mons"] if m["name"] == VOUT]
        self.assertEqual(self.placed_after(ds, "layout"), (0, 0))
        ds.stop()
        logs = [m for m in ds.logs if "enabled local output" in m]
        self.assertEqual(len(logs), 1, ds.logs)
        self.assertIn("no enabled local output", logs[0])

    def test_positive_control_a_present_primary_is_silent(self):
        ds = self.service()
        self.assertEqual(self.placed_after(ds, "attach"), (740, 1080))
        ds.stop()
        self.assertFalse([m for m in ds.logs if "enabled local output" in m], ds.logs)


class TestInstalledScalePolicy(unittest.TestCase):
    @unittest.skipUnless(os.access("/usr/bin/mios-gen", os.X_OK), "mios-gen not installed")
    def test_positive_matches_mios_gen_display_scale(self):
        need_bridge()
        out = subprocess.run(["/usr/bin/mios-gen", "display-scale", "--width", "1100", "--height", "2080",
                              "--dpi", "568", "--remote", "--attach-below", "0,0,1920,1080", "--format", "json"],
                             capture_output=True, text=True, timeout=20)
        self.assertEqual(out.returncode, 0, out.stderr)
        j = json.loads(out.stdout)
        tmp = tempfile.mkdtemp(prefix="mios-rdp-policy-")
        self.addCleanup(shutil.rmtree, tmp, True)
        hypr = Desktop(tmp)
        self.addCleanup(hypr.close)
        ds = DisplayService({"runtime_dir": tmp, "mode": "virtual", "virtual_output": VOUT, "linger_seconds": 0,
                             "primary_output": "HDMI-A-1", "display_scale_cmd": "/usr/bin/mios-gen"}, hypr.env)
        self.addCleanup(ds.stop)
        self.assertTrue(ds.call("attach", width=1100, height=2080)["ok"])
        r = ds.call("layout", width=1100, height=2080, dpi=568)
        self.assertEqual((r["x"], r["y"], r["scale"]), (j["position"]["x"], j["position"]["y"], j["scale"]))
        self.assertFalse([line for line in ds.logs if "legacy" in line])


# ---------------------------------------------------------------- 90 Hz target, dmabuf capture, stats

class TestPacingLive(_Live):
    """End to end (fake xrdp <-> bridge <-> fake wayvnc): a client slower than the display paces the virtual
    output down without losing frames, a client that speeds up gets target_hz back; "fixed" never paces.
    The bridge measures in 2 s windows, needs three slow ones and keeps changes 4 s apart."""

    def _run(self, **kw):
        seen = {}

        def script(cl):
            cl.delay = 0.09  # ~10 frames/s: the phone over its RDP link
            until(lambda: self.vout() is not None and self.vout()["refreshRate"] == 90.0)
            t0, f0 = time.monotonic(), cl.frames
            if kw.get("refresh_pacing") == "fixed":
                time.sleep(9.0)
            else:
                until(lambda: self.vout()["refreshRate"] == 30.0, timeout=16)
            seen["slow_fps"] = (cl.frames - f0) / (time.monotonic() - t0)
            seen["slow_hz"] = self.vout()["refreshRate"]
            t1, f1 = time.monotonic(), cl.frames
            time.sleep(1.2)
            seen["paced_fps"] = (cl.frames - f1) / (time.monotonic() - t1)
            cl.delay = 0.0  # the link got faster
            if kw.get("refresh_pacing") != "fixed":
                until(lambda: self.vout()["refreshRate"] == 90.0, timeout=16)
            seen["fast_hz"] = self.vout()["refreshRate"]
            seen["stats"] = json.loads(self.file("mios-rdp/stats.json"))

        cl = self.run_session(self.cfg(target_hz=90, **kw), script)
        self.assertEqual(cl.error, "")
        return seen

    def test_positive_slow_client_paced_down_then_back_up(self):
        s = self._run()
        self.assertEqual((s["slow_hz"], s["fast_hz"]), (30.0, 90.0))
        self.assertGreater(s["paced_fps"], 0.7 * s["slow_fps"])  # pacing never lowered what the client got
        self.assertEqual((s["stats"]["pacing"], s["stats"]["target_hz"]), ("adaptive", 90))
        self.assertIn(s["stats"]["output_hz"], (30, 90))
        self.assertTrue(any("pacing: the client takes" in m and "90 -> 30 Hz" in m for m in self.logs), self.logs)
        self.assertTrue(self.logged("pacing: the client keeps up"), self.logs)

    def test_negative_control_fixed_keeps_target_hz(self):
        s = self._run(refresh_pacing="fixed")
        self.assertEqual((s["slow_hz"], s["fast_hz"]), (90.0, 90.0))
        self.assertEqual(s["stats"]["pacing"], "fixed")
        self.assertFalse(self.logged("pacing:"))


class TestWayvncArgv(_FakeEnv):
    """mios-rdp bridge-config: wayvnc -f follows [remote.rdp].target_hz, -g follows capture_dmabuf."""

    def argv(self, **rdp):
        out = os.path.join(self.tmp, "vnc")
        os.mkdir(out)
        p = subprocess.run(["bash", _RDP, "bridge-config", out], env=self.env(FAKE_RDP_JSON=json.dumps(rdp)),
                           capture_output=True, text=True, timeout=30)
        self.assertEqual(p.returncode, 0, p.stderr)
        with open(os.path.join(out, "bridge.json")) as f:
            cfg = json.load(f)
        shutil.rmtree(out)
        return cfg["wayvnc_argv"], cfg, p.stderr

    @staticmethod
    def fps(argv):
        return int(argv[argv.index("-f") + 1])

    def test_positive_defaults_90_hz_and_dmabuf(self):
        argv, cfg, _ = self.argv()
        self.assertEqual(self.fps(argv), 90)
        self.assertIn("-g", argv)
        self.assertEqual(cfg["target_hz"], 90)
        argv, cfg, _ = self.argv(target_hz=120)
        self.assertEqual((self.fps(argv), cfg["target_hz"]), (120, 120))
        argv, _, _ = self.argv(max_fps=45)  # legacy key only
        self.assertEqual(self.fps(argv), 45)

    def test_negative_dmabuf_off_and_invalid_rate(self):
        argv, _, _ = self.argv(capture_dmabuf=False)
        self.assertNotIn("-g", argv)
        argv, _, err = self.argv(target_hz="fast")
        self.assertEqual(self.fps(argv), 90)
        self.assertIn("invalid [remote.rdp].target_hz", err)
        argv, _, _ = self.argv(target_hz=90, max_fps=30)  # target_hz wins over the legacy cap
        self.assertEqual(self.fps(argv), 90)
        self.assertNotIn("30", argv[argv.index("-f") + 1])

    def test_pacing_keys_reach_the_bridge(self):
        _, cfg, _ = self.argv()
        self.assertEqual((cfg["refresh_pacing"], cfg["min_hz"]), ("adaptive", 30))
        argv, cfg, _ = self.argv(refresh_pacing="fixed", min_hz=45)
        self.assertEqual((cfg["refresh_pacing"], cfg["min_hz"]), ("fixed", 45))
        self.assertEqual(self.fps(argv), 90)  # wayvnc's capture ceiling stays target_hz either way


class TestOwnDesktop(_FakeEnv):
    """[remote.rdp].mode: a connection gets the person's own desktop without a screen, never a display in the live one."""

    def config(self, **rdp):
        gen = os.path.join(self.tmp, "gen")
        with open(gen, "w") as f:
            f.write("#!/bin/sh\n[ \"$2\" = session-path ] && echo /run/user/1/md-remote HEADLESS-MIOS\n")
        os.chmod(gen, 0o755)
        out = tempfile.mkdtemp(dir=self.tmp)
        p = subprocess.run(["bash", _RDP, "bridge-config", out], capture_output=True, text=True, timeout=30,
                           env=self.env(FAKE_RDP_JSON=json.dumps(rdp), MIOS_GEN=gen))
        self.assertEqual(p.returncode, 0, p.stderr)
        with open(os.path.join(out, "bridge.json")) as f:
            return json.load(f)

    def test_default_is_the_own_desktop(self):
        for rdp in ({}, {"mode": "virtual"}):  # "virtual", the second display in the live session, is its old name
            c = self.config(**rdp)
            self.assertEqual((c["own_desktop"], c["mode"], c["virtual_output"], c["virtual_attach"], c["keep_virtual_output"]),
                             (True, "virtual", "HEADLESS-MIOS", "0x0", True))
            # Input devices of the machine would reach the live session; sound is the desktop's.
            self.assertEqual((c["redirect"]["touch"], c["redirect"]["pen"]), (False, False))
            self.assertEqual(c["native"]["audio_server"], "unix:/run/user/1/md-remote/pulse/native")

    def test_negative_a_shared_screen_gets_no_display(self):
        c = self.config(mode="mirror")
        self.assertNotIn("own_desktop", c)
        self.assertEqual(c["mode"], "mirror")


class TestSessionInstance(unittest.TestCase):
    """A nested Hyprland (test compositor running as a window, started with WAYLAND_DISPLAY) must never
    capture the remote display, even when it is newer than the operator's session."""

    def setUp(self):
        self.rt = tempfile.mkdtemp(prefix="mios-rdp-inst-")
        self.addCleanup(shutil.rmtree, self.rt, True)
        self.hypr = Desktop(self.rt, session=False)
        self.addCleanup(self.hypr.close)

    def live_instance(self):
        fn = subprocess.run(["sed", "-n", "/^_live_instance()/,/^}/p", _RDP], capture_output=True, text=True).stdout
        return subprocess.run(["bash", "-c", fn + '\n_live_instance "$1"', "x", self.rt],
                              capture_output=True, text=True, timeout=10).stdout.strip()

    def bridge_instance(self):
        """The one instance the bridge talked to when a client attached, or None when it refused."""
        need_bridge()
        ds = DisplayService({"runtime_dir": self.rt, "mode": "virtual", "virtual_output": VOUT, "linger_seconds": 0,
                             "display_scale_cmd": _exe(self.rt, "mios-gen", FAKE_POLICY)}, self.hypr.env)
        try:
            before = len(self.hypr.calls)
            r = ds.call("attach", width=1280, height=720)
            used = {(sig, display) for _, sig, display, *_ in self.hypr.calls[before:]}
        finally:
            ds.stop()
        if not r["ok"]:
            self.assertEqual((r["error"], used), ("no live Hyprland session", set()))
            return None
        self.assertEqual(len(used), 1, used)
        return used.pop()

    def test_positive_session_wins_over_a_newer_nested_instance(self):
        self.hypr.instance("session", "wayland-1", nested=False, age=3600)
        self.hypr.instance("nested", "wayland-2", nested=True, age=1)
        self.assertEqual(self.live_instance(), "session wayland-1")
        self.assertEqual(self.bridge_instance(), ("session", "wayland-1"))

    def test_negative_control_newest_session_still_wins_and_nested_alone_is_refused(self):
        self.hypr.instance("old", "wayland-1", nested=False, age=3600)
        self.hypr.instance("new", "wayland-2", nested=False, age=1)
        self.assertEqual(self.live_instance(), "new wayland-2")
        self.assertEqual(self.bridge_instance(), ("new", "wayland-2"))  # without a nested one the newest session is used, as before
        shutil.rmtree(os.path.join(self.rt, "hypr"))
        self.hypr.instance("nested", "wayland-3", nested=True, age=1)
        self.assertEqual(self.live_instance(), "")
        self.assertIsNone(self.bridge_instance())


if __name__ == "__main__":
    unittest.main(verbosity=2)
