#!/usr/bin/env python3
"""Task 2156: the SSOT carries a CI determinism policy (bake twice, compare manifests)."""
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TOML = ROOT / "usr/share/mios/mios.toml"
COMPARE_OK = {"manifest_digest", "config_digest", "layer_digests", "rootfs_diff_ids"}


def validate(d):
    """Return a list of problems with a [ci.determinism] table (empty = valid)."""
    errs = []
    if not isinstance(d, dict):
        return ["[ci.determinism] missing"]
    if d.get("mode") not in ("report", "required"):
        errs.append("mode must be report|required")
    if not isinstance(d.get("bakes"), int) or d["bakes"] < 2:
        errs.append("bakes must be an integer >= 2")
    if not isinstance(d.get("green_runs_to_promote"), int) or d["green_runs_to_promote"] < 1:
        errs.append("green_runs_to_promote must be >= 1")
    cmp_ = d.get("compare")
    if not cmp_ or not set(cmp_) <= COMPARE_OK or "manifest_digest" not in cmp_:
        errs.append("compare must include manifest_digest and only known keys")
    if d.get("source_date_epoch") in (None, ""):
        errs.append("source_date_epoch must be set")
    al = d.get("allowlist_paths")
    if not isinstance(al, list) or any(not isinstance(p, str) or p in ("*", "**", "") for p in al):
        errs.append("allowlist_paths must be a list of non-wildcard-all globs")
    if not d.get("diffoscope_report"):
        errs.append("diffoscope_report must name the report file")
    return errs


class DeterminismPolicy(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        with TOML.open("rb") as f:
            cls.table = tomllib.load(f).get("ci", {}).get("determinism")

    def test_policy_present_and_valid(self):
        self.assertEqual(validate(self.table), [])

    def test_starts_report_only(self):
        self.assertEqual(self.table["mode"], "report")

    def test_negative_cases(self):
        good = dict(self.table)
        for key, bad in [("mode", "off"), ("bakes", 1), ("compare", ["layer_digests"]),
                         ("allowlist_paths", ["*"]), ("source_date_epoch", ""),
                         ("diffoscope_report", "")]:
            with self.subTest(key=key):
                self.assertTrue(validate({**good, key: bad}), key)
        self.assertTrue(validate(None))


if __name__ == "__main__":
    unittest.main()
