# AI-hint: Reference tooling (source-only, no CLI or production hook): guard that applies a phone_mode plan to the owner's private HEADLESS-MIOS output only after verifying the owner's sockets, a private monitor layout and no connected WayVNC client, rolling back on an unverified result.
# AI-related: tools/patches/portal/phone_mode.py, tools/patches/portal/test_private_output_apply.py
# AI-doc: tools/patches/portal/README.md
"""Source-only private-output guard; no CLI, authentication or production hook.

The trusted caller must verify the desktop owner and hold an exclusion context
fencing all admissions to the private seat, including direct WayVNC clients.
A Python process lock alone is insufficient. This module implements no fence.
"""
from dataclasses import dataclass
import json
import math
import os
from pathlib import Path
import re
import stat
import subprocess
import time

from phone_mode import phone_mode


OUTPUT = "HEADLESS-MIOS"
TIMEOUT = 1.5


class Refused(RuntimeError):
    """A private-seat precondition failed."""


@dataclass(frozen=True)
class State:
    identity: tuple
    mode: tuple

    def matches(self, mode):
        return self.mode[:2] == mode[:2] and abs(self.mode[2] - mode[2]) < 0.2


@dataclass(frozen=True)
class Outcome:
    status: str
    previous: tuple
    desired: tuple


def valid_mode(mode):
    w, h, rate = mode
    return (type(w) is int and type(h) is int and 64 <= w <= 8192 and 64 <= h <= 8192
            and type(rate) in (int, float) and math.isfinite(rate) and 1 <= rate <= 240)


class PrivateOutput:
    """Only the existing owner-private runtime, Hyprland instance and VNC socket."""

    def __init__(self, uid, signature, display):
        if type(uid) is not int or uid <= 0 or uid != os.getuid() or uid != os.geteuid():
            raise Refused("not the private seat owner")
        if not isinstance(signature, str) or not re.fullmatch(r"[A-Za-z0-9_-]{1,160}", signature):
            raise Refused("invalid private compositor instance")
        if not isinstance(display, str) or not re.fullmatch(r"wayland-[0-9]{1,6}", display):
            raise Refused("invalid private Wayland display")
        self.uid = uid
        self.base = Path("/run/user") / str(uid)
        self.runtime = self.base / "md-remote"
        self.instance = self.runtime / "hypr" / signature
        self.display = self.runtime / display
        self.hypr = self.instance / ".socket.sock"
        self.vnc = self.base / "mios-vnc" / "control.sock"
        self.env = {"XDG_RUNTIME_DIR": str(self.runtime),
                    "HYPRLAND_INSTANCE_SIGNATURE": signature, "WAYLAND_DISPLAY": display}

    def _inode(self, path, kind):
        try:
            info = path.lstat()
        except OSError as exc:
            raise Refused("private runtime or control socket unavailable") from exc
        if not kind(info.st_mode) or info.st_uid != self.uid:
            raise Refused("private runtime or control socket owner mismatch")
        if kind is stat.S_ISDIR and info.st_mode & 0o022:
            raise Refused("private runtime directory is writable by another user")
        return info.st_dev, info.st_ino

    def _identity(self):
        dirs = (self.base, self.runtime, self.runtime / "hypr", self.instance, self.vnc.parent)
        sockets = (self.display, self.hypr, self.vnc)
        return (tuple(self._inode(p, stat.S_ISDIR) for p in dirs)
                + tuple(self._inode(p, stat.S_ISSOCK) for p in sockets))

    def _call(self, argv):
        try:
            result = subprocess.run(argv, env=self.env, stdin=subprocess.DEVNULL,
                                    capture_output=True, text=True, timeout=TIMEOUT, check=True)
        except (OSError, subprocess.SubprocessError, UnicodeError) as exc:
            raise Refused("private display control command failed or timed out") from exc
        return result.stdout.strip()

    def _json(self, argv):
        try:
            return json.loads(self._call(argv))
        except ValueError as exc:
            raise Refused("ambiguous private display control response") from exc

    def _vnc(self, command):
        return self._json(["/usr/bin/wayvncctl", "-j", "-S", str(self.vnc), command])

    def snapshot(self):
        before = self._identity()
        if self._vnc("client-list") != []:
            raise Refused("WayVNC occupied or ambiguous")
        outputs = self._vnc("output-list")
        if (not isinstance(outputs, list) or len(outputs) != 1
                or not isinstance(outputs[0], dict) or outputs[0].get("name") != OUTPUT
                or outputs[0].get("captured") is not True):
            raise Refused("WayVNC is not attached exclusively to the private output")
        monitors = self._json(["/usr/bin/hyprctl", "-j", "monitors", "all"])
        if not isinstance(monitors, list) or len(monitors) != 1 or not isinstance(monitors[0], dict):
            raise Refused("expected exactly one private compositor monitor")
        mon = monitors[0]
        if (mon.get("name") != OUTPUT or mon.get("disabled") is not False
                or mon.get("mirrorOf") not in ("none", "")
                or (mon.get("x"), mon.get("y"), mon.get("scale"), mon.get("transform")) != (0, 0, 1, 0)):
            raise Refused("not the expected isolated private layout")
        mode = tuple(mon.get(k) for k in ("width", "height", "refreshRate"))
        mid = mon.get("id")
        if type(mid) is not int or mid < 0 or not valid_mode(mode):
            raise Refused("invalid private compositor mode")
        if self._vnc("client-list") != [] or self._identity() != before:
            raise Refused("private seat changed during inspection")
        return State((*before, mid), mode)

    def set_mode(self, identity, expected_mode, mode):
        current = self.snapshot()
        if not valid_mode(mode) or current.identity != identity or not current.matches(expected_mode):
            raise Refused("private seat or mode changed before update")
        w, h, rate = mode
        lua = (f'hl.monitor({{output = "{OUTPUT}", mode = "{w}x{h}@{rate:.3f}", '
               'position = "0x0", scale = 1, transform = 0})')
        if self._call(["/usr/bin/hyprctl", "eval", lua]) != "ok":
            raise Refused("compositor did not acknowledge mode update")


def apply_phone_mode(viewport, device, *, admission_fence):
    """Use an authenticated, exclusively fenced, already-attached empty seat."""
    desired = phone_mode(*viewport)
    if admission_fence is None:
        raise Refused("trusted seat admission fence required")
    with admission_fence:
        initial = device.snapshot()
        if initial.matches(desired):
            return Outcome("unchanged", initial.mode, desired)
        try:
            device.set_mode(initial.identity, initial.mode, desired)
            for retry in range(3):
                if retry:
                    time.sleep(0.10)
                current = device.snapshot()
                if current.identity != initial.identity:
                    raise Refused("private seat changed during update")
                if current.matches(desired):
                    return Outcome("applied", initial.mode, desired)
        except Refused:
            pass
        # A timed-out request may have applied. Restore only on the exact
        # same empty seat and over the exact mode we requested.
        try:
            current = device.snapshot()
            if current.identity == initial.identity and current.matches(desired):
                device.set_mode(initial.identity, desired, initial.mode)
                for retry in range(3):
                    if retry:
                        time.sleep(0.10)
                    current = device.snapshot()
                    if current.identity != initial.identity:
                        raise Refused("private seat changed during rollback")
                    if current.matches(initial.mode):
                        return Outcome("rolled-back", initial.mode, desired)
        except Refused:
            pass
        return Outcome("unverified", initial.mode, desired)
