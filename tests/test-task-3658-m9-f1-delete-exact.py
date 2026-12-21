#!/usr/bin/env python3
# AI-hint: task_3658 -- only getty@tty2 retains the /dev/null mask and file ceilings were lowered.
# AI-related: usr/share/mios/mios.toml, docs/agy/w10-live-boot/overlay/etc/systemd/system/
import os, tempfile, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
UNITS = ROOT / "docs/agy/w10-live-boot/overlay/etc/systemd/system"
with open(ROOT / "usr/share/mios/mios.toml", "rb") as fh:
    CFG = tomllib.load(fh)
LEG = CFG["legibility"]

def has_tty2_mask(directory):
    unit = directory / "getty@tty2.service"
    return unit.is_symlink() and os.readlink(unit) == "/dev/null"

def duplicate_names(directory):
    seen, dups = {}, []
    for p in sorted(directory.glob("getty@tty*.service")):
        b = os.readlink(p).encode() if p.is_symlink() else p.read_bytes()
        if b in seen:
            dups.append(p.name)
        seen.setdefault(b, p.name)
    return dups

class DeleteExact(unittest.TestCase):
    def test_no_identical_getty_copies(self):
        self.assertEqual(duplicate_names(UNITS), [])

    def test_tty2_mask_targets_dev_null(self):
        self.assertTrue(has_tty2_mask(UNITS))

    def test_rejects_wrong_tty2_target(self):
        for target in ("/dev/zero", "/dev/./null"):
            with self.subTest(target=target), tempfile.TemporaryDirectory(prefix="mios-tty2-") as d:
                units = Path(d)
                (units / "getty@tty2.service").symlink_to(target)
                self.assertFalse(has_tty2_mask(units))

    def test_detects_duplicate_getty_mask(self):
        with tempfile.TemporaryDirectory(prefix="mios-tty2-") as d:
            units = Path(d)
            (units / "getty@tty2.service").symlink_to("/dev/null")
            self.assertTrue(has_tty2_mask(units))
            self.assertEqual(duplicate_names(units), [])
            (units / "getty@tty3.service").symlink_to("/dev/null")
            self.assertEqual(duplicate_names(units), ["getty@tty3.service"])

    def test_tracked_files_ceiling_lowered(self):
        self.assertLessEqual(LEG["max_tracked_files"], 4584)

    def test_docs_domain_lowered(self):
        self.assertLessEqual(LEG["file_budget"]["domains"]["docs"]["max_files"], 680)

    def test_negative_detector_sees_a_planted_copy(self):
        with tempfile.TemporaryDirectory(prefix="mios-tty2-") as d:
            d = Path(d)
            (d / "getty@tty2.service").write_text("x")
            (d / "getty@tty3.service").write_text("x")
            self.assertEqual(duplicate_names(d), ["getty@tty3.service"])
            (d / "getty@tty3.service").write_text("y")
            self.assertEqual(duplicate_names(d), [])

if __name__ == "__main__":
    unittest.main()
