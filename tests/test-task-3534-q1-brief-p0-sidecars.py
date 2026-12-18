"""task_3534 (Q1): the sidecar bake is an SSOT profile key: full=1, core (cloud/dev)=0; offline media keep stored."""
import re
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SSOT = ROOT / "usr/share/mios/mios.toml"


def load(text=None):
    return tomllib.loads(text if text is not None else SSOT.read_text())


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

    def test_negative_cloud_bake_planted(self):
        t = re.sub(r"(\[profiles\.core\][\s\S]*?\nbake\s*=\s*)0", r"\g<1>1", SSOT.read_text(), count=1)
        self.assertFalse(bake_ok(load(t)))

    def test_negative_key_missing(self):
        t = re.sub(r"\nbake\s*=\s*1\n", "\n", SSOT.read_text(), count=1)
        self.assertFalse(bake_ok(load(t)))


if __name__ == "__main__":
    unittest.main()
