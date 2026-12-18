#!/usr/bin/env python3
"""Task 1811: the resolver twin gates run the crate's --emit json as a third leg."""
import importlib.util, json, os, stat, subprocess, sys, tempfile, unittest

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
spec = importlib.util.spec_from_file_location("check_runtime", os.path.join(ROOT, "tools", "check-runtime.py"))
cr = importlib.util.module_from_spec(spec)
spec.loader.exec_module(cr)


def fake(d, body):
    p = os.path.join(d, "mios-resolver")
    with open(p, "w") as f:
        f.write("#!/bin/sh\n" + body + "\n")
    os.chmod(p, os.stat(p).st_mode | stat.S_IXUSR)
    return p


class ThirdLeg(unittest.TestCase):
    def test_helpers_exist(self):
        for n in ("rt_direct_binary", "rt_crate_json_exports", "rt_diff_exports"):
            self.assertTrue(hasattr(cr, n), n)

    def test_diff_equal_and_empty_equals_absent(self):
        self.assertEqual(cr.rt_diff_exports({"A": "1", "B": ""}, {"A": "1"}, set(), "x"), [])

    def test_diff_detects_crate_only_divergence(self):
        out = cr.rt_diff_exports({"MIOS_AI_MODEL": "a"}, {"MIOS_AI_MODEL": "b"}, set(), "x")
        self.assertEqual(len(out), 1)
        self.assertIn("MIOS_AI_MODEL", out[0])

    def test_diff_honours_ignore(self):
        self.assertEqual(cr.rt_diff_exports({"K": "a"}, {"K": "b"}, {"K"}, "x"), [])

    def test_crate_json_parsed_from_binary(self):
        with tempfile.TemporaryDirectory() as d:
            b = fake(d, """echo '{"exports":{"MIOS_X":"1","MIOS_N":2},"merged":{}}'""")
            self.assertEqual(cr.rt_crate_json_exports(b, ROOT, dict(os.environ)), {"MIOS_X": "1", "MIOS_N": "2"})

    def test_crate_failure_raises(self):
        with tempfile.TemporaryDirectory() as d:
            b = fake(d, "exit 3")
            with self.assertRaises(Exception):
                cr.rt_crate_json_exports(b, ROOT, dict(os.environ))

    def test_absent_binary_falls_back(self):
        old = os.environ.get("MIOS_NATIVE_BIN_DIR")
        os.environ["MIOS_NATIVE_BIN_DIR"] = "/nonexistent"
        try:
            r = cr.rt_direct_binary(ROOT, None)
            self.assertTrue(r is None or os.path.isfile(r))
            self.assertIsNone(cr.rt_direct_binary(ROOT, "/nonexistent/mios-resolver") if r is None else None)
        finally:
            if old is None:
                os.environ.pop("MIOS_NATIVE_BIN_DIR")
            else:
                os.environ["MIOS_NATIVE_BIN_DIR"] = old

    def test_parity_check_runs_crate_json(self):
        s = open(os.path.join(ROOT, "automation", "98-drift-checks.sh")).read()
        self.assertIn('"$_nat" --emit json', s)
        self.assertIn("mios-resolver --emit json and mios_toml.py disagree", s)


if __name__ == "__main__":
    unittest.main()
