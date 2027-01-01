#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
# AI-hint: Two-sided test for task_429 PSI monitor (parser + throttle policy).
import importlib.util
import os
import tempfile
import unittest

_ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
_SRC = os.path.join(_ROOT, "usr/lib/mios/agent-pipe/mios_psi.py")
_spec = importlib.util.spec_from_file_location("mios_psi_t429", _SRC)
psi = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(psi)

LINE = "some avg10=%s avg60=0.00 avg300=0.00 total=12\n"


def _proc(tmp, vals):
    d = os.path.join(tmp, "pressure")
    os.makedirs(d, exist_ok=True)
    for res, v in vals.items():
        with open(os.path.join(d, res), "w") as f:
            f.write(LINE % v)
            if res != "cpu":
                f.write("full avg10=0.00 avg60=0.00 avg300=0.00 total=0\n")
    return d


def _sampler(d, **kw):
    return psi.PsiSampler(proc_dir=d, enabled=True, warning_threshold=40.0,
                          critical_threshold=70.0, hysteresis_clear_pct=30.0,
                          hysteresis_crit_clear_pct=60.0, **kw)


class Positive(unittest.TestCase):
    def test_parse_line(self):
        t, m = psi.parse_psi_line("some avg10=1.50 avg60=2.00 avg300=3.00 total=99")
        self.assertEqual(t, "some")
        self.assertEqual((m.avg10, m.avg60, m.avg300, m.total), (1.5, 2.0, 3.0, 99))

    def test_parse_content_some_full(self):
        rp = psi.parse_psi_content(LINE % "5.00" + "full avg10=2.00 avg60=0 avg300=0 total=1\n", "io")
        self.assertEqual(rp.some.avg10, 5.0)
        self.assertEqual(rp.full.avg10, 2.0)

    def test_levels(self):
        with tempfile.TemporaryDirectory() as tmp:
            for v, lvl in (("1.00", "NORMAL"), ("50.00", "WARNING")):
                d = _proc(tmp, {"cpu": v, "memory": "0.00", "io": "0.00"})
                s = _sampler(d)
                self.assertEqual(s.sample_once().level, lvl)
                self.assertFalse(s.is_throttled())

    def test_memory_critical_throttles(self):
        with tempfile.TemporaryDirectory() as tmp:
            d = _proc(tmp, {"cpu": "0.00", "memory": "90.00", "io": "0.00"})
            s = _sampler(d)
            smp = s.sample_once()
            self.assertEqual(smp.level, "CRITICAL")
            self.assertTrue(s.is_throttled())


class Negative(unittest.TestCase):
    def test_malformed_lines_rejected(self):
        for bad in ("", "garbage", "some", "some avg60=1.0", "some avg10=abc",
                    "partial avg10=1.0", "# some avg10=1.0"):
            self.assertEqual(psi.parse_psi_line(bad), (None, None), bad)

    def test_malformed_content_is_zero_pressure(self):
        rp = psi.parse_psi_content("junk\nsome avg10=x\n", "memory")
        self.assertEqual(rp.some.avg10, 0.0)
        self.assertIsNone(rp.full)

    def test_malformed_file_never_throttles(self):
        with tempfile.TemporaryDirectory() as tmp:
            d = os.path.join(tmp, "pressure")
            os.makedirs(d)
            for r in ("cpu", "memory", "io"):
                with open(os.path.join(d, r), "w") as f:
                    f.write("some avg10=nan-junk\n")
            s = _sampler(d)
            self.assertFalse(s.sample_once().throttled)

    def test_missing_psi_unavailable_no_throttle(self):
        with tempfile.TemporaryDirectory() as tmp:
            d = os.path.join(tmp, "absent")
            self.assertFalse(psi.is_psi_available(d))
            self.assertIsNone(psi.read_psi_file(os.path.join(d, "cpu"), "cpu"))
            smp = _sampler(d).sample_once()
            self.assertFalse(smp.available)
            self.assertEqual(smp.level, "NORMAL")
            self.assertFalse(smp.throttled)

    def test_inverted_thresholds_rejected(self):
        for w, c in ((70.0, 40.0), (50.0, 50.0), (-1.0, 70.0), (float("nan"), 70.0)):
            with self.assertRaises(ValueError, msg=(w, c)):
                psi.PsiSampler(proc_dir="/nonexistent", enabled=True,
                               warning_threshold=w, critical_threshold=c)


if __name__ == "__main__":
    unittest.main()
