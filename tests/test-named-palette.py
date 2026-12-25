#!/usr/bin/env python3
# AI-hint: usr/lib/mios/mios_toml.py lays a named palette ([theme].palette_name over [theme.palettes.<name>]) over [colors] and
#          [theme.palette.dark/light]; "mios", an empty name and an unknown name keep [colors]. The native resolver, and the palettes
#          themselves, are tested in src/mios-rs/mios-tests/src/theme_and_apps/theme.rs.
# AI-related: usr/lib/mios/mios_toml.py, usr/share/mios/mios.toml [theme.palettes]
import sys, tempfile, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "usr/lib/mios"))
import mios_toml  # noqa: E402

VENDOR = ROOT / "usr/share/mios/mios.toml"
SSOT = tomllib.loads(VENDOR.read_text())
PALETTES = SSOT["theme"].get("palettes", {})
DEFAULT_NAME = SSOT["theme"]["palette_name"]
VARIANTS = ("dark", "light")
UNKNOWN = DEFAULT_NAME + "-" + "-".join(PALETTES)      # a name no table carries, built from the SSOT's own names


def colour_keys(palette):
    return {k: v for k, v in palette.items() if isinstance(v, str) and k != "label"}


class NamedPalette(unittest.TestCase):
    def setUp(self):
        self.assertTrue(PALETTES, "mios.toml names no [theme.palettes]")
        self.assertNotIn(DEFAULT_NAME, PALETTES, "the vendor default must keep [colors] as written")
        self.tmp = tempfile.TemporaryDirectory()
        self.user = Path(self.tmp.name, "mios.toml")

    def tearDown(self):
        self.tmp.cleanup()

    def select(self, name):
        self.user.write_text(f'[theme]\npalette_name = "{name}"\n')

    def python_merge(self, name):
        self.select(name)
        merged = {}
        for p in (str(VENDOR), str(self.user)):
            mios_toml.deep_merge(merged, mios_toml._load_one(p))
        return mios_toml.apply_named_palette(merged)

    def test_python_selection(self):
        for name, palette in PALETTES.items():
            with self.subTest(name):
                merged = self.python_merge(name)
                self.assertEqual({k: merged["colors"][k] for k in colour_keys(palette)}, colour_keys(palette))
                self.assertNotIn("label", merged["colors"])
                for variant in VARIANTS:
                    for key, value in palette.get(variant, {}).items():
                        self.assertEqual(merged["theme"]["palette"][variant][key], value)

    def test_python_default_and_unknown_keep_colors(self):
        for name in (DEFAULT_NAME, "", UNKNOWN):
            with self.subTest(name):
                self.assertEqual(mios_toml.colors(self.python_merge(name))["bg"], SSOT["colors"]["bg"])


if __name__ == "__main__":
    unittest.main()
