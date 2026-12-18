#!/usr/bin/env python3
"""task_3412: mios.toml [boot_trust] records UKI vs composefs vs MOK separately and the /usr,/etc,/var fate per transition."""
import os
import tomllib
import unittest

ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
FATES = {"survives", "merged", "replaced", "lost"}


def load(path=None):
    with open(path or os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb") as fh:
        return tomllib.load(fh)


def problems(bt, root=ROOT):
    out = []
    if not bt:
        return ["[boot_trust] missing"]
    chain = bt.get("uki_chain", [])
    if chain[-1:] != ["signed-uki"] or "shim" not in chain:
        out.append("uki_chain must end in signed-uki and start from shim")
    if bt.get("mok_is_uki_evidence") is not False:
        out.append("MOK must not count as UKI evidence")
    if not {"verity", "signed"} <= set(bt.get("composefs_modes", [])):
        out.append("composefs_modes must list verity and signed")
    if not os.path.isfile(os.path.join(root, bt.get("gate", "/nonexistent"))):
        out.append("gate script missing")
    for name in ("upgrade", "rollback"):
        t = bt.get("transitions", {}).get(name)
        if not t:
            out.append(f"transition {name} missing")
            continue
        for tree in ("usr", "etc", "var"):
            if t.get(tree) not in FATES:
                out.append(f"{name}.{tree} has no recorded fate")
    return out


class BootTrust(unittest.TestCase):
    def test_ssot_section_valid(self):
        self.assertEqual(problems(load().get("boot_trust")), [])

    def test_var_survives_both(self):
        t = load()["boot_trust"]["transitions"]
        self.assertEqual((t["upgrade"]["var"], t["rollback"]["var"]), ("survives", "survives"))

    def test_negative_missing_section(self):
        self.assertTrue(problems(None))

    def test_negative_mok_as_evidence(self):
        bt = dict(load()["boot_trust"], mok_is_uki_evidence=True)
        self.assertIn("MOK must not count as UKI evidence", problems(bt))

    def test_negative_unrecorded_fate(self):
        bt = load()["boot_trust"]
        bad = dict(bt, transitions={"upgrade": dict(bt["transitions"]["upgrade"], etc="assumed"),
                                    "rollback": bt["transitions"]["rollback"]})
        self.assertIn("upgrade.etc has no recorded fate", problems(bad))


if __name__ == "__main__":
    unittest.main()
