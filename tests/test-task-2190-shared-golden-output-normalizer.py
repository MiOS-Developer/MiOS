#!/usr/bin/env python3
# AI-hint: Task 2190 gate: the shared normalizer makes producer output byte-identical across runner paths.
# AI-related: tools/testlib/normalize.sh, usr/share/mios/mios.toml
import os
import subprocess
import tempfile
import tomllib
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
NORM = os.path.join(ROOT, "tools/testlib/normalize.sh")


def norm(text, root, env=None):
    return subprocess.run(["bash", NORM, root], input=text, capture_output=True,
                          text=True, env=env)


def producer(root, pid, stamp, dur):
    return ("check %s/etc/x ok\n%s/usr/share\nstarted %s pid=%d\nsvc[%d]: done in %s\n"
            % (root, root, stamp, pid, pid, dur))


class Normalizer(unittest.TestCase):
    def test_two_runner_paths_identical(self):
        a = norm(producer("/runner/a/mios", 101, "2026-01-02T03:04:05Z", "1.25s"), "/runner/a/mios")
        b = norm(producer("/other/b/work", 99999, "2027-09-09 10:11:12+02:00", "812ms"), "/other/b/work")
        self.assertEqual(a.returncode, 0, a.stderr)
        self.assertEqual(a.stdout, b.stdout)
        for tok in ("@ROOT@/etc/x", "@TS@", "pid=@PID@", "svc[@PID@]", "@DUR@"):
            self.assertIn(tok, a.stdout)

    def test_no_raw_values_remain(self):
        out = norm(producer("/runner/a/mios", 4242, "2026-01-02T03:04:05Z", "3s"), "/runner/a/mios").stdout
        for raw in ("/runner/a", "2026-01-02", "4242", "3s"):
            self.assertNotIn(raw, out)

    def test_negative_other_text_untouched(self):
        text = "name mios-drift-runner v1.2.3 count 42\n/usr/share/mios\n"
        self.assertEqual(norm(text, "/runner/a/mios").stdout, text)

    def test_negative_prefix_path_not_scrubbed(self):
        text = "/runner/a/mios-other/x\n"
        self.assertEqual(norm(text, "/runner/a/mios").stdout, text)

    def test_negative_empty_root_refused(self):
        self.assertNotEqual(norm("x\n", "/").returncode, 0)

    def test_env_preamble_matches_ssot(self):
        with open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb") as fh:
            cfg = tomllib.load(fh)["testlib"]["normalize"]
        out = subprocess.run(["bash", NORM, "--env"], capture_output=True, text=True).stdout
        self.assertIn("export LC_ALL=%s\n" % cfg["lc_all"], out)
        self.assertIn("export TZ=%s\n" % cfg["tz"], out)
        self.assertIn("export SOURCE_DATE_EPOCH=%s\n" % cfg["source_date_epoch"], out)
        self.assertEqual(cfg["lc_all"], "C")
        self.assertEqual(cfg["tz"], "UTC")

    def test_root_defaults_to_repo(self):
        with tempfile.TemporaryDirectory():
            r = subprocess.run(["bash", NORM], input=ROOT + "/etc\n", capture_output=True, text=True)
        self.assertEqual(r.stdout, "@ROOT@/etc\n")


if __name__ == "__main__":
    unittest.main()
