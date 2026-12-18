#!/usr/bin/env python3
# AI-hint: Named palettes ([theme].palette_name over [theme.palettes.<name>]): a person's tier picks one and both resolvers
#          (mios_toml.py and the native mios-resolver) lay it over [colors] and [theme.palette.dark/light]; "mios", an empty
#          name and an unknown name keep [colors]. Every palette, its name and its colours are read from mios.toml: each one
#          is sixteen distinct ANSI swatches and every role it sets is one of them.
# AI-related: usr/lib/mios/mios_toml.py, tools/native/mios-resolver/src/palette.rs, tools/native/mios-resolver/src/layers.rs, usr/share/mios/mios.toml [theme.palettes]
import os, subprocess, sys, tempfile, tomllib, unittest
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


def native_resolver():
    override = os.environ.get("MIOS_RESOLVER_BIN")
    if override:
        return override if os.access(override, os.X_OK) else None
    for cand in sorted((ROOT / "tools/native/target").glob("*/mios-resolver")) + sorted(
            (ROOT / "tools/native/target").glob("*/*/mios-resolver")):
        if os.access(cand, os.X_OK):
            return str(cand)
    return None


class NamedPalette(unittest.TestCase):
    def setUp(self):
        self.assertTrue(PALETTES, "mios.toml names no [theme.palettes]")
        self.assertNotIn(DEFAULT_NAME, PALETTES, "the vendor default must keep [colors] as written")
        self.tmp = tempfile.TemporaryDirectory()
        self.user = Path(self.tmp.name, "mios.toml")
        self.env = {"MIOS_USER_TOML": str(self.user), "MIOS_USER_TOML_D": str(Path(self.tmp.name, "mios.d")),
                    "MIOS_HOST_TOML": str(Path(self.tmp.name, "host.toml")),
                    "MIOS_HOST_TOML_D": str(Path(self.tmp.name, "host.d"))}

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

    def test_every_palette_is_sixteen_swatches(self):
        for name, palette in PALETTES.items():
            with self.subTest(name):
                slots = [v for k, v in palette.items() if k.startswith("ansi_")]
                self.assertEqual(len(slots), 16)
                self.assertEqual(len(set(slots)), 16)
                self.assertEqual(set(colour_keys(palette)) - set(SSOT["colors"]), set(), "keys outside [colors]")
                for key, value in colour_keys(palette).items():
                    self.assertIn(value, slots, key)
                for variant in VARIANTS:
                    for key, value in palette.get(variant, {}).items():
                        self.assertIn(value, slots, f"{variant}.{key}")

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

    def test_native_matches(self):
        binary = native_resolver()
        if not binary:
            self.skipTest("mios-resolver is not built (cd tools/native && cargo build -p mios-resolver)")
        cases = [(name, colour_keys(p).get("bg", SSOT["colors"]["bg"])) for name, p in PALETTES.items()]
        for name, bg in cases + [(UNKNOWN, SSOT["colors"]["bg"])]:
            with self.subTest(name):
                self.select(name)
                out = subprocess.run([binary, "--root", str(ROOT), "--emit", "shell"], capture_output=True, text=True,
                                     env={**os.environ, **self.env, "MIOS_TOML_ROOT": str(ROOT)}, check=True).stdout
                self.assertIn(f"export MIOS_COLOR_BG='{bg}'", out)


if __name__ == "__main__":
    unittest.main()
