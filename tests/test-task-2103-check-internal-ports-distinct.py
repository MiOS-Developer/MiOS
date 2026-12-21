#!/usr/bin/env python3
"""task_2103: check_internal_ports_distinct reds an [ports].*_internal equal to its published sibling."""
import os, re, shutil, subprocess, tempfile, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
GATE = os.path.join(ROOT, "automation", "98-drift-checks.sh")
TOML = os.path.join(ROOT, "usr", "share", "mios", "mios.toml")


def run_check(toml_text):
    with tempfile.TemporaryDirectory() as d:
        os.makedirs(os.path.join(d, "usr/share/mios"))
        with open(os.path.join(d, "usr/share/mios/mios.toml"), "w") as fh:
            fh.write(toml_text)
        env = dict(os.environ, MIOS_DRIFT_CHECK_ROOT=d)
        return subprocess.run(["bash", GATE, "check_internal_ports_distinct"],
                              env=env, capture_output=True, text=True, timeout=60)


class InternalPortsDistinct(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.base = open(TOML, encoding="utf-8").read()

    def test_dispatch_registered(self):
        gate = open(GATE, encoding="utf-8").read()
        self.assertRegex(gate, r"(?m)^    _run_check check_internal_ports_distinct$")
        self.assertIn("ADR-0012", gate.split("check_internal_ports_distinct()")[0][-300:])

    def test_current_ssot_passes(self):
        r = run_check(self.base)
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_equal_to_published_reds(self):
        r = run_check(self.base.replace("firecrawl_internal = 3002", "firecrawl_internal = 8820", 1))
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("firecrawl_internal", r.stderr)

    def test_searxng_internal_equal_reds(self):
        text, count = re.subn(r"(?m)^(searxng_internal\s*=\s*)\d+", r"\g<1>8800", self.base, count=1)
        self.assertEqual(count, 1)
        r = run_check(text)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("searxng_internal", r.stderr)

    def test_pairing_map_comes_from_toml(self):
        # a new pair declared only in TOML is enforced; removing the table reds
        extra = self.base.replace("[ports.internal_pairs]\n",
                                  "[ports.internal_pairs]\nrdp_internal = \"rdp\"\n", 1)
        extra = re.sub(r"(?m)^\[ports\]\n", "[ports]\nrdp_internal = 8300\n", extra, count=1)
        self.assertNotEqual(run_check(extra).returncode, 0)
        gone = re.sub(r"(?ms)^\[ports\.internal_pairs\]\n.*?(?=^\[)", "", self.base, count=1)
        self.assertNotEqual(run_check(gone).returncode, 0)

    def test_missing_published_sibling_reds(self):
        t = self.base.replace("[ports.internal_pairs]\n", "[ports.internal_pairs]\nx_internal = \"nope\"\n", 1)
        self.assertNotEqual(run_check(t).returncode, 0)


if __name__ == "__main__":
    unittest.main()
