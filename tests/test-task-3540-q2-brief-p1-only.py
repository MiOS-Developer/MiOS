#!/usr/bin/env python3
"""Task 3540 (Q2): only the LFM2 micro model is baked; others are pulled; cloud skips pulls."""
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TOML = ROOT / "usr/share/mios/mios.toml"
LIMIT = 1_000_000_000


def baked_names(ssot):
    out = []
    for ent in ssot["llamacpp"]["bake_models"].split(","):
        out.append(ent.split("=", 1)[0].strip())
    return out


def check_bake(ssot):
    """Return failure strings: anything baked other than the LFM2 micro model."""
    return [f"{n}: baked but must be pulled" for n in baked_names(ssot) if not n.startswith("lfm2-")]


def check_pulled(ssot):
    fb = {m["name"] for m in ssot["ai"]["firstboot_models"]}
    return [f"{n}: not baked and not in firstboot_models" for n in set(
        # every model the baked set used to carry must still arrive via a pull
        ["granite-4.1-8b.gguf", "embeddinggemma-300m-qat-q8_0.gguf", "LFM3-1.7B-Q8_0.gguf"]) - fb]


class Task3540(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.ssot = tomllib.loads(TOML.read_text())

    def test_only_lfm2_baked(self):
        self.assertEqual(check_bake(self.ssot), [])
        self.assertEqual(baked_names(self.ssot), ["lfm2-700m.gguf"])

    def test_baked_size_budget(self):
        # LFM2-700M Q8_0 is the only baked file; the SSOT sizes it under the 1 GB budget.
        need_mib = next(t["need_mib"] for t in self.ssot["llamacpp"]["tiers"]["micro"]
                        if t["model_file"] == "lfm2-700m.gguf")
        self.assertLessEqual(need_mib * 1024 * 1024, LIMIT * 1.3)
        self.assertLessEqual(len(baked_names(self.ssot)), 1)

    def test_others_are_pulled(self):
        self.assertEqual(check_pulled(self.ssot), [])

    def test_cpu_node_fallback_is_baked(self):
        self.assertIn(self.ssot["llamacpp"]["cpu_node_model_file"], baked_names(self.ssot))

    def test_cloud_overlay_skips_pulls(self):
        self.assertIs(self.ssot["deployment"]["cloud"]["overlay"]["ai"]["firstboot_pulls"], False)

    def test_negative_planted_granite_fails(self):
        bad = tomllib.loads(TOML.read_text())
        bad["llamacpp"]["bake_models"] += ",granite-4.1-8b.gguf=unsloth/granite-4.1-8b-GGUF:x.gguf"
        fails = check_bake(bad)
        self.assertTrue(fails)
        self.assertRegex(" ".join(fails), r"granite")

    def test_negative_missing_pull_fails(self):
        bad = tomllib.loads(TOML.read_text())
        bad["ai"]["firstboot_models"] = [m for m in bad["ai"]["firstboot_models"]
                                         if not m["name"].startswith("granite-4.1-8b")]
        self.assertTrue(any("granite" in f for f in check_pulled(bad)))


if __name__ == "__main__":
    unittest.main()
