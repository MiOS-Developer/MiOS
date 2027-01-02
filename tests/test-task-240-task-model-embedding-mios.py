#!/usr/bin/env python3
# AI-hint: task_240: [field.model_store] declares the offline model store from SSOT keys, resolved checksums.
"""task_240: [field.model_store] declares the offline model store from SSOT keys, resolved checksums."""
import pathlib, tomllib, unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
CFG = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())


def dig(d, dotted):
    for k in dotted.split("."):
        d = d[k]
    return d


class ModelStore(unittest.TestCase):
    def setUp(self):
        self.m = CFG.get("field", {}).get("model_store")
        self.assertIsInstance(self.m, dict, "[field.model_store] missing")

    def test_sources_resolve_to_ssot_values(self):
        gguf = dig(CFG, self.m["gguf_source"])
        self.assertTrue(all("=" in e and ":" in e for e in gguf.split(",")))
        self.assertIn("/", dig(CFG, self.m["awq_source"]))

    def test_targets(self):
        self.assertEqual(self.m["gguf_target"], CFG["llamacpp"]["models_dir"])
        self.assertTrue(self.m["awq_target"].startswith("/var/"))  # /usr is read-only on bootc
        self.assertEqual(self.m["gate_file"], "config.json")

    def test_checksum_is_resolved(self):
        self.assertEqual(self.m["checksum"], "resolved")
        self.assertIn(self.m["redistribution"], ("weights", "fetch-manifest"))

    def test_negative_bad_source_key(self):
        with self.assertRaises(KeyError):
            dig(CFG, "ai.nonexistent.bake_model")

    def test_negative_hardcoded_refused(self):
        self.assertNotEqual(self.m["checksum"], "hardcoded")
        self.assertFalse(any(k.startswith("sha256") for k in self.m))


if __name__ == "__main__":
    unittest.main()
