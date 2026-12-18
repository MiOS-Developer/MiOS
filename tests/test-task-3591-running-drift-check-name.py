#!/usr/bin/env python3
"""Task 3591: a drift check run by name reports every violation, not the first."""
import pathlib, re, subprocess, tempfile, unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "automation" / "98-drift-checks.sh"

FIXTURE = r'''
check_fixture_two() {
    echo "[98-drift-checks] fixture"
    _violation "planted one"
    _violation "planted two"
    false
    _violation "planted three"
}
check_fixture_clean() { echo "[98-drift-checks] clean"; }
'''


def run(name):
    text = SCRIPT.read_text()
    head, sep, tail = text.rpartition('\nmain "$@"')
    assert sep, "script no longer ends with main"
    with tempfile.TemporaryDirectory(dir="/var/tmp" if pathlib.Path("/var/tmp").is_dir() else None) as d:
        d = pathlib.Path(d)
        (d / "automation").mkdir()
        s = d / "automation" / "98-drift-checks.sh"
        s.write_text(head + FIXTURE + sep + tail)
        return subprocess.run(["bash", str(s), name], capture_output=True, text=True,
                              env={"PATH": "/usr/bin:/bin", "MIOS_DRIFT_CHECK_ROOT": str(d)})


class ByName(unittest.TestCase):
    def test_every_violation_reported(self):
        r = run("check_fixture_two")
        self.assertEqual(len(re.findall(r"VIOLATION", r.stderr)), 3, r.stderr)
        self.assertEqual(r.returncode, 1)

    def test_clean_check_passes(self):
        r = run("check_fixture_clean")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertNotIn("VIOLATION", r.stderr)

    def test_unknown_check_rejected(self):
        self.assertEqual(run("check_nope").returncode, 2)


if __name__ == "__main__":
    unittest.main()
