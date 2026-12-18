#!/usr/bin/env python3
# AI-hint: task_3658 -- the getty@tty3..6 duplicates are gone, the kept copy resolves, ceilings were lowered.
# AI-related: usr/share/mios/mios.toml, docs/agy/w10-live-boot/overlay/etc/systemd/system/
import os, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
UNITS = ROOT / "docs/agy/w10-live-boot/overlay/etc/systemd/system"
with open(ROOT / "usr/share/mios/mios.toml", "rb") as fh:
    CFG = tomllib.load(fh)
LEG = CFG["legibility"]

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

    def test_kept_copy_resolves(self):
        self.assertTrue((UNITS / "getty@tty2.service").is_symlink())

    def test_tracked_files_ceiling_lowered(self):
        self.assertLessEqual(LEG["max_tracked_files"], 4584)

    def test_docs_domain_lowered(self):
        self.assertLessEqual(LEG["file_budget"]["domains"]["docs"]["max_files"], 680)

    def test_negative_detector_sees_a_planted_copy(self):
        import tempfile
        with tempfile.TemporaryDirectory() as d:
            d = Path(d)
            (d / "getty@tty2.service").write_text("x")
            (d / "getty@tty3.service").write_text("x")
            self.assertEqual(duplicate_names(d), ["getty@tty3.service"])
            (d / "getty@tty3.service").write_text("y")
            self.assertEqual(duplicate_names(d), [])

if __name__ == "__main__":
    unittest.main()
