#!/usr/bin/env python3
"""task_2116: nohc_allowlist bare-port exempt_patterns are generated from [ports] and diff-gated."""
import pathlib, shutil, subprocess, tempfile, tomllib, unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "automation" / "35-render-ports.sh"
TOML = ROOT / "usr" / "share" / "mios" / "mios.toml"


def run(mode, toml):
    return subprocess.run(["bash", str(SCRIPT), "--nohc-" + mode, str(toml)],
                          capture_output=True, text=True)


class NohcGenerated(unittest.TestCase):
    def setUp(self):
        self.tmp = pathlib.Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.toml = self.tmp / "mios.toml"
        shutil.copy(TOML, self.toml)

    def test_committed_matches_generated(self):
        r = run("check", TOML)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_block_covers_ports_table(self):
        d = tomllib.loads(TOML.read_text())
        pats = d["security"]["nohc_allowlist"]["exempt_patterns"]
        for k in d["security"]["nohc_allowlist"]["loopback_port_keys"]:
            self.assertIn(":%d(?![0-9])" % d["ports"][k], pats)

    def test_moving_a_port_regenerates(self):
        self.toml.write_text(self.toml.read_text().replace(
            "chrome_cdp         = 9222", "chrome_cdp         = 9333"))
        self.assertEqual(run("check", self.toml).returncode, 1)
        self.assertEqual(run("write", self.toml).returncode, 0)
        self.assertEqual(run("check", self.toml).returncode, 0)
        pats = tomllib.loads(self.toml.read_text())["security"]["nohc_allowlist"]["exempt_patterns"]
        self.assertIn(":9333(?![0-9])", pats)
        self.assertNotIn(":9222(?![0-9])", pats)

    def test_hand_edit_is_drift(self):
        self.toml.write_text(self.toml.read_text().replace('    ":9222(?![0-9])",\n', '', 1))
        self.assertEqual(run("check", self.toml).returncode, 1)

    def test_unknown_key_rejected(self):
        self.toml.write_text(self.toml.read_text().replace('"chrome_cdp"]', '"no_such_port"]'))
        r = run("check", self.toml)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("no_such_port", r.stderr)


if __name__ == "__main__":
    unittest.main()
