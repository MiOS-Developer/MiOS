#!/usr/bin/env python3
"""Task 2648: [build.module_signing.gpu] declares the host GPU driver signing contract."""
import pathlib, tomllib, unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
VENDORS = {"nvidia", "amdgpu", "xe", "i915"}


def check(cfg):
    """Return a list of problems with a [build.module_signing.gpu] table."""
    errs = []
    if not isinstance(cfg, dict):
        return ["missing [build.module_signing.gpu]"]
    oot, intree, boot = (cfg.get(k) for k in ("out_of_tree", "in_tree", "boot_load"))
    for k, v in (("out_of_tree", oot), ("in_tree", intree), ("boot_load", boot)):
        if not isinstance(v, list) or not v:
            errs.append(f"{k} must be a non-empty list")
    if errs:
        return errs
    if cfg.get("runtime_build") is not False:
        errs.append("runtime_build must be false (no host-side compilation)")
    if "{kver}" not in str(cfg.get("extra_dir", "")):
        errs.append("extra_dir must carry {kver}")
    if not any(m.startswith("nvidia") for m in oot):
        errs.append("out_of_tree lacks nvidia")
    if {"amdgpu", "xe", "i915"} - set(intree):
        errs.append("in_tree lacks amdgpu/xe/i915")
    if set(oot) & set(intree):
        errs.append("module both out_of_tree and in_tree")
    if not VENDORS <= set(boot):
        errs.append("boot_load must cover nvidia, amdgpu, xe, i915")
    return errs


class T(unittest.TestCase):
    def cfg(self):
        d = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
        return d.get("build", {}).get("module_signing", {}).get("gpu")

    def test_ssot_valid(self):
        self.assertEqual(check(self.cfg()), [])

    def test_signing_table_intact(self):
        ms = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())["build"]["module_signing"]
        self.assertIn("ca_cert", ms)

    def test_negatives(self):
        good = self.cfg()
        self.assertTrue(check(None))
        self.assertTrue(check({**good, "runtime_build": True}))
        self.assertTrue(check({**good, "in_tree": ["amdgpu"]}))
        self.assertTrue(check({**good, "boot_load": ["nvidia"]}))
        self.assertTrue(check({**good, "out_of_tree": ["nvidia", "xe"]}))
        self.assertTrue(check({**good, "extra_dir": "/x"}))


if __name__ == "__main__":
    unittest.main()
