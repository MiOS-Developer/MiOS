#!/usr/bin/env python3
"""task 2326: the _harvest staging area has a decided end state and a ratchet."""
import os, shutil, subprocess, sys, tempfile, unittest

ROOT = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
try:
    import tomllib
except ModuleNotFoundError:
    import tomli as tomllib


def fixture(toml_extra, files):
    d = tempfile.mkdtemp(prefix="harvest-fx-")
    os.makedirs(os.path.join(d, "tools"))
    os.makedirs(os.path.join(d, "usr/share/mios/reference"))
    os.makedirs(os.path.join(d, "usr/lib/mios"))
    shutil.copy(os.path.join(ROOT, "usr/lib/mios/mios_comments.py"), os.path.join(d, "usr/lib/mios"))
    shutil.copy(os.path.join(ROOT, "tools/mios_tracked.py"), os.path.join(d, "tools/mios_tracked.py"))
    shutil.copy(os.path.join(ROOT, "tools/check-docs.py"), os.path.join(d, "tools/check-docs.py"))
    with open(os.path.join(d, "usr/share/mios/mios.toml"), "w") as fh:
        fh.write("[docs]\nmax_unmigrated_narrative = 0\n" + toml_extra)
    hd = os.path.join(d, "usr/share/doc/mios/manual/_harvest")
    os.makedirs(hd)
    for name, body in files.items():
        with open(os.path.join(hd, name), "w") as fh:
            fh.write(body)
    return d


def gate(d):
    return subprocess.run([sys.executable, os.path.join(d, "tools/check-docs.py"), "ratchet-monotone"],
                          capture_output=True, text=True)


HARV = "[docs.harvest]\nend_state = \"appendix\"\nmax_files = 2\nmax_words = 6\n"


class HarvestRatchet(unittest.TestCase):
    def test_ssot_decides_end_state(self):
        with open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb") as fh:
            h = tomllib.load(fh)["docs"]["harvest"]
        self.assertEqual(h["end_state"], "appendix")
        self.assertGreater(h["max_files"], 0)

    def test_repo_within_ceiling(self):
        r = gate(ROOT)
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_within_ceiling_passes(self):
        d = fixture(HARV, {"a.md": "one two three", "b.md": "four"})
        self.assertEqual(gate(d).returncode, 0)

    def test_too_many_files_fails(self):
        d = fixture(HARV, {"a.md": "x", "b.md": "x", "c.md": "x"})
        r = gate(d)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("max_files", r.stderr)

    def test_too_many_words_fails(self):
        d = fixture(HARV, {"a.md": "a b c d e f g"})
        r = gate(d)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("max_words", r.stderr)

    def test_missing_ceiling_fails(self):
        d = fixture("", {"a.md": "x"})
        self.assertNotEqual(gate(d).returncode, 0)


if __name__ == "__main__":
    unittest.main()
