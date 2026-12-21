"""task_3534 (Q1): the sidecar bake is an SSOT profile key: full=1, core (cloud/dev)=0; offline media keep stored."""
import tomllib
import unittest
from copy import deepcopy
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SSOT = ROOT / "usr/share/mios/mios.toml"


def load():
    return tomllib.loads(SSOT.read_text())


def bake_ok(d):
    p = d["profiles"]
    full, core = p["full"].get("bake"), p["core"].get("bake")
    return full == 1 and core == 0 and "cloud" in p["core"]["targets"]


class Sidecars(unittest.TestCase):
    def test_full_bakes_core_skips(self):
        d = load()
        self.assertEqual(d["profiles"]["full"]["bake"], 1)
        self.assertEqual(d["profiles"]["core"]["bake"], 0)
        self.assertTrue(bake_ok(d))

    def test_core_list_nonempty_and_offline_stored(self):
        d = load()
        self.assertTrue(d["build"]["bake"]["core"])
        self.assertEqual(d["bootc_install"]["bound_images"], "stored")

    def test_negative_profile_bake(self):
        baseline = load()
        self.assertTrue(bake_ok(baseline))
        for profile, other, wrong in (("full", "core", 0), ("core", "full", 1)):
            for case in ("missing", "wrong"):
                with self.subTest(profile=profile, case=case):
                    candidate = deepcopy(baseline)
                    target = candidate["profiles"][profile]
                    if case == "missing":
                        del target["bake"]
                    else:
                        target["bake"] = wrong
                    self.assertEqual(candidate["profiles"][other], baseline["profiles"][other])
                    self.assertFalse(bake_ok(candidate))


if __name__ == "__main__":
    unittest.main()
