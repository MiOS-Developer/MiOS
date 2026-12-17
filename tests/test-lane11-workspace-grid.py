#!/usr/bin/env python3
# AI-hint: Drives the native workspace hook (mios-agent-relay --workspace-view/--workspace-hook) against a private tmux server and asserts the Agents grid for 1, 4 and 13 workers, paging, the full-grid toggle, and one refused key.
# AI-related: tools/native/mios-agent-relay/src/workspace_hook.rs, usr/share/mios/tmux/mios-keys.tmux.conf, usr/share/mios/mios.toml [mcp.tmux.workspace]
# AI-functions: Grid.setUp, Grid.test_one_worker, Grid.test_four_workers, Grid.test_thirteen_workers_page, Grid.test_monitor_toggle, Grid.test_refused_view
"""Lane 11 workspace grid test (stdlib unittest, run as `python3 tests/test-lane11-workspace-grid.py`).

Builds the relay from this checkout (CARGO_TARGET_DIR defaults to /var/tmp/mios-lane-x570-lane11-workspace/target; set
MIOS_LANE11_RELAY to test a prebuilt binary instead) and drives it on a private `tmux -L` server, never the default
socket. Workers are fixture panes tagged the way the launcher tags them.
"""
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TARGET = os.environ.get("CARGO_TARGET_DIR", "/var/tmp/mios-lane-x570-lane11-workspace/target")
COLS, ROWS = 192, 50
FORMAT = "#{pane_id}|#{pane_left}|#{pane_top}|#{pane_width}|#{pane_height}|#{pane_title}|#{pane_pid}"


def build_relay() -> str:
    prebuilt = os.environ.get("MIOS_LANE11_RELAY")
    if prebuilt:
        return prebuilt
    env = dict(os.environ, CARGO_TARGET_DIR=TARGET, CARGO_BUILD_JOBS=os.environ.get("CARGO_BUILD_JOBS", "4"))
    subprocess.run(["cargo", "build", "-p", "mios-agent-relay"], cwd=ROOT / "tools/native", env=env, check=True,
                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    found = sorted(Path(TARGET).glob("*/debug/mios-agent-relay")) + sorted(Path(TARGET).glob("debug/mios-agent-relay"))
    if not found:
        raise RuntimeError(f"no mios-agent-relay under {TARGET}")
    return str(max(found, key=lambda p: p.stat().st_mtime))


@unittest.skipUnless(shutil.which("tmux") and shutil.which("cargo"), "tmux and cargo are required")
class Grid(unittest.TestCase):
    relay = ""
    serial = 0

    @classmethod
    def setUpClass(cls):
        cls.relay = build_relay()

    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="mios-lane11-")
        run = Path(self.tmp, "run")
        run.mkdir(mode=0o700)
        host = Path(self.tmp, "host.toml")
        host.write_text('[mcp.tmux.workspace]\nresource_command = "exec sleep 3600"\n')
        vendor = ROOT / "usr/share/mios/mios.toml"  # this checkout's SSOT, not the installed copy
        none = Path(self.tmp, "absent")
        self.env = dict(os.environ, MIOS_TOML_ROOT=str(ROOT), MIOS_TOML=str(vendor),
                        MIOS_VENDOR_TOML=str(vendor), MIOS_VENDOR_TOML_D=str(none / "vendor.d"),
                        MIOS_HOST_TOML=str(host), MIOS_HOST_TOML_D=str(none / "host.d"),
                        MIOS_USER_TOML=str(none / "user.toml"), MIOS_USER_TOML_D=str(none / "user.d"),
                        XDG_RUNTIME_DIR=str(run))
        self.env.pop("TMUX", None)
        self.env.pop("TMUX_PANE", None)
        Grid.serial += 1
        self.sock = f"x570-lane11-workspace-test-{os.getpid()}-{Grid.serial}"
        self.tmux("new-session", "-d", "-s", "main", "-x", str(COLS), "-y", str(ROWS), "sleep 3600")
        self.head = self.tmux("display-message", "-p", "-t", "main", "#{pane_id}")
        self.relay_run("--workspace-hook", "ensure")
        self.window = self.tmux("display-message", "-p", "-t", self.head, "#{window_id}")
        self.storage = f"mios-workspace-{self.head.lstrip('%')}"
        self.assertTrue(self.tmux("has-session", "-t", f"={self.storage}") is not None, "storage session missing")
        self.workers = []

    def tearDown(self):
        subprocess.run(["tmux", "-L", self.sock, "-f", "/dev/null", "kill-server"], capture_output=True)
        shutil.rmtree(self.tmp, ignore_errors=True)

    def tmux(self, *args):
        r = subprocess.run(["tmux", "-L", self.sock, "-f", "/dev/null", *args], env=self.env, capture_output=True,
                           text=True, timeout=30)
        self.assertEqual(r.returncode, 0, f"tmux {args}: {r.stderr}")
        return r.stdout.rstrip("\n")

    def relay_run(self, *args):
        """Run the relay inside the head pane (so TMUX/TMUX_PANE witness it), as a key or hook would."""
        cmd = f"TMUX_PANE={self.head} {self.relay} " + " ".join(args)
        self.tmux("run-shell", "-t", self.head, cmd)

    def add_workers(self, n):
        for _ in range(n):
            i = len(self.workers) + 1
            pane = self.tmux("new-window", "-d", "-P", "-F", "#{pane_id}", "-t", f"{self.storage}:", "exec sleep 3600")
            for key, value in (("@mios-workspace-worker", self.head), ("@mios-workspace-slot", str(i + 1)),
                               ("@mios-mcp-owner", f"w{i}")):
                self.tmux("set-option", "-p", "-t", pane, key, value)
            self.tmux("select-pane", "-t", pane, "-T", f"worker {i}")
            self.workers.append(pane)
        self.relay_run("--workspace-view", "auto")

    def panes(self):
        rows = [r.split("|") for r in self.tmux("list-panes", "-t", self.window, "-F", FORMAT).splitlines()]
        return {r[0]: tuple(int(x) for x in r[1:5]) + (r[5], r[6]) for r in rows}

    def opt(self, name):
        return self.tmux("display-message", "-p", "-t", self.window, f"#{{{name}}}")

    def fixed(self):
        """Geometry of the head, monitor and metrics panes: they must never move."""
        p = self.panes()
        ids = [self.head, self.opt("@mios-workspace-observer"), self.opt("@mios-workspace-resource")]
        self.assertTrue(all(i in p for i in ids), f"head/monitor/metrics must be visible: {ids} in {sorted(p)}")
        return {i: p[i][:4] for i in ids}

    def shown_workers(self):
        p = self.panes()
        return [w for w in self.workers if w in p]

    def test_one_worker(self):
        before = self.fixed()
        self.add_workers(1)
        self.assertEqual(self.shown_workers(), self.workers)
        self.assertEqual(len(self.panes()), 4, "head, monitor, metrics and one worker; the idle spawn cell yields to it")
        self.assertEqual(self.fixed(), before)

    def test_four_workers(self):
        before = self.fixed()
        self.add_workers(4)
        self.assertEqual(self.shown_workers(), self.workers)
        self.assertEqual(len(self.panes()), 7)
        for w in self.workers:
            _, _, width, height, *_ = self.panes()[w]
            self.assertGreaterEqual((width, height), (36, 8), f"{w} too small to read")
        self.assertEqual(self.fixed(), before)

    def test_thirteen_workers_page(self):
        before = self.fixed()
        self.add_workers(13)
        shown = self.shown_workers()
        if len(shown) == 13:
            self.fail("relay build has no visible_workers cap in main.rs (REPORT: main.rs hunk); all 13 shrink into one page")
        self.assertLessEqual(len(shown), 12)
        self.assertEqual(self.fixed(), before)
        for w in shown:
            _, _, width, height, *_ = self.panes()[w]
            self.assertGreaterEqual((width, height), (30, 8), f"{w} too small to read")
        pids = {w: self.tmux("display-message", "-p", "-t", w, "#{pane_pid}") for w in self.workers}
        first_page = set(shown)
        self.relay_run("--workspace-view", "page-down")
        second = set(self.shown_workers())
        self.assertNotEqual(second, first_page, "page-down shows other workers")
        self.assertIn(self.workers[-1], second)
        self.assertEqual(self.tmux("display-message", "-p", "-t", self.workers[-1], "#{pane_active}"), "1")
        self.assertEqual(self.fixed(), before, "paging never moves head, monitor or metrics")
        self.relay_run("--workspace-view", "page-up")
        self.assertEqual(set(self.shown_workers()), first_page, "page-up returns to the first page")
        self.assertEqual(self.fixed(), before)
        for w, pid in pids.items():  # paging parks panes, it never restarts or kills a worker
            self.assertEqual(self.tmux("display-message", "-p", "-t", w, "#{pane_pid}"), pid)

    def test_monitor_toggle(self):
        before = self.fixed()
        self.add_workers(4)
        self.assertEqual(self.opt("@mios-workspace-layout"), "desktop")
        self.relay_run("--workspace-view", "toggle-workers")
        self.assertTrue(self.opt("@mios-workspace-layout").startswith("workers_"), self.opt("@mios-workspace-layout"))
        self.assertEqual(self.shown_workers(), self.workers)
        self.relay_run("--workspace-view", "toggle-workers")
        self.assertEqual(self.opt("@mios-workspace-layout"), "desktop")
        self.assertEqual(self.fixed(), before, "the desktop view comes back exactly")

    def test_refused_view(self):
        self.add_workers(4)
        before, layout, active = self.panes(), self.opt("@mios-workspace-layout"), self.opt("@mios-workspace-active")
        self.relay_run("--workspace-view", "page-sideways")
        self.assertEqual(self.panes(), before, "a refused key changes nothing")
        self.assertEqual((self.opt("@mios-workspace-layout"), self.opt("@mios-workspace-active")), (layout, active))
        log = Path(self.env["XDG_RUNTIME_DIR"], "mios-workspace-hook", "hook.log").read_text()
        self.assertIn("invalid workspace view value", log)
        # Outside tmux the keys refuse before any layout work and exit quietly.
        r = subprocess.run([self.relay, "--workspace-view", "page-down"], env=self.env, capture_output=True, text=True)
        self.assertEqual((r.returncode, r.stdout, r.stderr), (0, "", ""))


if __name__ == "__main__":
    unittest.main(verbosity=2)
