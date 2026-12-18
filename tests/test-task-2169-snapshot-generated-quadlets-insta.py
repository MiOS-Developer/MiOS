#!/usr/bin/env python3
"""task_2169: rendered Quadlets are insta-snapshotted; a lost @sha256 pin fails the snapshot."""
import re, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CRATE = ROOT / "tools/native/mios-render-quadlets"
PIN = re.compile(r"@sha256:[0-9a-f]{64}")


def snap_dir():
    cfg = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
    return ROOT / cfg["build"]["quadlet_render"].get("snapshot_dir", "")


def pins_lost(accepted, rendered):
    """True when a rendered unit has fewer @sha256 pins than its accepted snapshot."""
    return len(PIN.findall(rendered)) < len(PIN.findall(accepted))


class QuadletSnapshot(unittest.TestCase):
    def test_ssot_names_snapshot_dir(self):
        self.assertTrue(snap_dir().relative_to(ROOT).parts[:3] == ("tools", "native", "mios-render-quadlets"))

    def test_insta_is_wired(self):
        self.assertIn("insta", (CRATE / "Cargo.toml").read_text())
        t = CRATE / "tests/quadlet_snapshots.rs"
        self.assertTrue(t.is_file(), "missing render snapshot test")
        self.assertIn("assert_snapshot!", t.read_text())

    def test_snap_files_committed(self):
        snaps = list(snap_dir().glob("*.snap"))
        self.assertGreater(len(snaps), 0, "no accepted .snap files")
        self.assertFalse(list(snap_dir().glob("*.snap.new")))

    def test_pinned_unit_snapshot_keeps_pin(self):
        snaps = [s.read_text() for s in snap_dir().glob("*.snap")]
        self.assertTrue(any("Image=" in s and PIN.search(s) for s in snaps),
                        "no snapshot records an @sha256-pinned Image=")

    def test_drift_gate_points_at_insta(self):
        self.assertIn("cargo insta", (ROOT / "automation/98-drift-checks.sh").read_text())

    def test_negative_strip_pin_in_a_snapshot_is_detected(self):
        for s in snap_dir().glob("*.snap"):
            t = s.read_text()
            if PIN.search(t):
                self.assertTrue(pins_lost(t, PIN.sub("", t)))
                return
        self.fail("no pinned snapshot to strip")

    def test_negative_pin_strip_detected(self):
        pinned = "Image=ghcr.io/x/y@sha256:" + "a" * 64
        self.assertTrue(pins_lost(pinned, "Image=ghcr.io/x/y:latest"))
        self.assertFalse(pins_lost(pinned, pinned))


if __name__ == "__main__":
    unittest.main()
