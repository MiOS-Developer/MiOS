#!/usr/bin/env python3
# AI-hint: Named palettes ([theme].palette_name over [theme.palettes.<name>]): a person's tier picks one and both resolvers
#          (mios_toml.py and the native mios-resolver) lay it over [colors] and [theme.palette.dark/light]; "mios", an empty
#          name and an unknown name keep [colors]. Also pins soft-warm-autumn-16 (Gaboo's desktop) to its sixteen swatches.
# AI-related: usr/lib/mios/mios_toml.py, tools/native/mios-resolver/src/palette.rs, tools/native/mios-resolver/src/layers.rs, usr/share/mios/mios.toml [theme.palettes]
import os, subprocess, sys, tempfile, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "usr/lib/mios"))
import mios_toml  # noqa: E402

VENDOR = ROOT / "usr/share/mios/mios.toml"
AUTUMN = ["#3E2A22", "#943630", "#5E643B", "#8C5230", "#23384A", "#7A4458", "#26636B", "#DFD5C5",
          "#42403E", "#DF9B76", "#8FA08C", "#D6A85A", "#B2ABA1", "#C9ABB5", "#A8C3BC", "#F5EFE2"]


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
        self.tmp = tempfile.TemporaryDirectory()
        self.user = Path(self.tmp.name, "mios.toml")
        self.env = {"MIOS_USER_TOML": str(self.user), "MIOS_USER_TOML_D": str(Path(self.tmp.name, "mios.d")),
                    "MIOS_HOST_TOML": str(Path(self.tmp.name, "host.toml")),
                    "MIOS_HOST_TOML_D": str(Path(self.tmp.name, "host.d"))}

    def tearDown(self):
        self.tmp.cleanup()

    def python_merge(self, name):
        self.user.write_text(f'[theme]\npalette_name = "{name}"\n')
        merged = {}
        for p in (str(VENDOR), str(self.user)):
            mios_toml.deep_merge(merged, mios_toml._load_one(p))
        return mios_toml.apply_named_palette(merged)

    def test_vendor_palette_is_the_sixteen_swatches(self):
        data = tomllib.loads(VENDOR.read_text())
        autumn = data["theme"]["palettes"]["soft-warm-autumn-16"]
        slots = [v for k, v in autumn.items() if k.startswith("ansi_")]
        self.assertEqual(slots, AUTUMN)
        self.assertEqual(len(set(slots)), 16)
        for key, value in autumn.items():      # every role is one of the sixteen
            if isinstance(value, str) and key != "label":
                self.assertIn(value, AUTUMN, key)
        for variant in ("dark", "light"):
            for key, value in autumn[variant].items():
                self.assertIn(value, AUTUMN, f"{variant}.{key}")
        self.assertEqual(data["theme"]["palette_name"], "mios")

    def test_python_selection(self):
        merged = self.python_merge("soft-warm-autumn-16")
        colors = mios_toml.colors(merged)
        self.assertEqual((colors["bg"], colors["fg"], colors["accent"]), ("#3E2A22", "#F5EFE2", "#26636B"))
        self.assertNotIn("label", merged["colors"])
        self.assertEqual(merged["theme"]["palette"]["dark"]["canvas"], "#23384A")
        self.assertEqual(merged["theme"]["palette"]["light"]["bg"], "#F5EFE2")

    def test_python_default_and_unknown_keep_colors(self):
        vendor_bg = tomllib.loads(VENDOR.read_text())["colors"]["bg"]
        for name in ("mios", "", "no-such-palette"):
            self.assertEqual(mios_toml.colors(self.python_merge(name))["bg"], vendor_bg, name)

    def test_native_matches(self):
        binary = native_resolver()
        if not binary:
            self.skipTest("mios-resolver is not built (cd tools/native && cargo build -p mios-resolver)")
        for name, bg in (("soft-warm-autumn-16", "#3E2A22"), ("no-such-palette", None)):
            self.user.write_text(f'[theme]\npalette_name = "{name}"\n')
            out = subprocess.run([binary, "--root", str(ROOT), "--emit", "shell"], capture_output=True, text=True,
                                 env={**os.environ, **self.env, "MIOS_TOML_ROOT": str(ROOT)}, check=True).stdout
            want = bg or tomllib.loads(VENDOR.read_text())["colors"]["bg"]
            self.assertIn(f"export MIOS_COLOR_BG='{want}'", out, name)


if __name__ == "__main__":
    unittest.main()
