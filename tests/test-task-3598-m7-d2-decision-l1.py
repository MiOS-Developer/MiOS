#!/usr/bin/env python3
"""task_3598: the M7 D2 ruling (L1 flavours) is recorded in the SSOT."""
import pathlib
import tomllib
import unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
REQUIRED = {"domains-from-ssot", "wg-ipkvm-admin-plane", "early-vfio-by-class-selector"}


def load():
    with open(ROOT / "usr/share/mios/mios.toml", "rb") as f:
        return tomllib.load(f)


def check(l1, cfg):
    """Return a list of problems with a [metal.l1] table."""
    errs = []
    fl = l1.get("flavours", [])
    if set(fl) != {"field", "metal"}:
        errs.append("both flavours must ship")
    if l1.get("default") not in fl:
        errs.append("default must be a shipped flavour")
    missing = REQUIRED - set(l1.get("contracts", []))
    if missing:
        errs.append("missing contracts: %s" % sorted(missing))
    sel = l1.get("class_selectors", "")
    node = cfg
    for part in sel.split("."):
        node = node.get(part) if isinstance(node, dict) else None
    if node is None:
        errs.append("class_selectors does not name an existing table")
    return errs


class L1Flavours(unittest.TestCase):
    def test_recorded_ruling(self):
        cfg = load()
        l1 = cfg["metal"]["l1"]
        self.assertEqual(check(l1, cfg), [])
        self.assertEqual(l1["default"], "field")
        self.assertEqual(l1["provision"], {"field": "metal"})

    def test_wg_ipkvm_exists(self):
        self.assertIn("wg-ipkvm", (ROOT / "usr/share/mios/mios.toml").read_text())

    def test_negative_cases(self):
        cfg = load()
        good = dict(cfg["metal"]["l1"])
        for patch, frag in (
            ({"flavours": ["field"]}, "both flavours"),
            ({"default": "bogus"}, "default"),
            ({"contracts": ["domains-from-ssot"]}, "missing contracts"),
            ({"class_selectors": "metal.nope"}, "class_selectors"),
        ):
            errs = check({**good, **patch}, cfg)
            self.assertTrue(any(frag in e for e in errs), (patch, errs))


if __name__ == "__main__":
    unittest.main()
