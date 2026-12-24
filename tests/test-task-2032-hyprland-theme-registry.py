#!/usr/bin/env python3
"""task_2032: the compositor shadow colour projects from mios.toml through wm_config_gen.py."""
import os, re, subprocess, tempfile, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TOML = ROOT / "usr/share/mios/mios.toml"
SHADOW_KEYS = ('rgb = "#0A0A0A"', 'alpha_active = "99"', 'alpha_inactive = "44"')


def render(toml_text):
    with tempfile.TemporaryDirectory() as d:
        t = Path(d) / "mios.toml"
        t.write_text(toml_text)
        env = dict(os.environ, MIOS_VENDOR_TOML=str(t))
        p = subprocess.run([str(ROOT / "tools/lib/miosd.sh"), "wm_config_gen.py", "--wm", "hyprland", "--out-dir", d],
                           env=env, capture_output=True, text=True)
        if p.returncode == 127:
            raise unittest.SkipTest(p.stderr.strip())
        out = Path(d) / "hyprland/hyprland.conf"
        return p, (out.read_text() if out.is_file() else "")


class ShadowFromSsot(unittest.TestCase):
    def test_default_render_uses_ssot_values(self):
        p, conf = render(TOML.read_text())
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertIn("col.shadow = rgba(0A0A0A99)", conf)
        self.assertIn("col.shadow_inactive = rgba(0A0A0A44)", conf)

    def test_changed_ssot_changes_output(self):
        text = TOML.read_text()
        self.assertIn(SHADOW_KEYS[0], text)
        p, conf = render(text.replace(SHADOW_KEYS[0], 'rgb = "#112233"').replace(SHADOW_KEYS[1], 'alpha_active = "7F"'))
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertIn("col.shadow = rgba(1122337F)", conf)
        self.assertIn("col.shadow_inactive = rgba(11223344)", conf)

    def test_every_rendered_colour_comes_from_the_ssot(self):
        colours = lambda conf: set(re.findall(r"(?:rgba\(|#)([0-9A-Fa-f]{6})", conf))
        text = TOML.read_text()
        p, conf = render(re.sub(r'"#[0-9A-Fa-f]{6}"', '"#123456"', text))
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertEqual(colours(conf), {"123456"})
        self.assertGreater(len(colours(render(text)[1])), 1)

    def test_bad_ssot_value_is_rejected(self):
        for old, new, key in ((SHADOW_KEYS[0], 'rgb = "not-a-colour"', "rgb"), (SHADOW_KEYS[1], 'alpha_active = "9"', "alpha_active")):
            p, conf = render(TOML.read_text().replace(old, new))
            self.assertEqual((p.returncode, conf), (1, ""), p.stderr)
            self.assertIn(f"[desktop.hyprland.shadow_tint].{key}", p.stderr)

    def test_tint_keys_stay_out_of_hyprland_config(self):
        # session.lua hands every key under [desktop.hyprland.config] to Hyprland, which
        # rejects unknown ones ("unknown config key 'decoration.shadow.rgb'").
        import tomllib
        data = tomllib.loads(TOML.read_text())
        shadow = data["desktop"]["hyprland"]["config"]["decoration"]["shadow"]
        self.assertFalse({"rgb", "alpha_active", "alpha_inactive"} & set(shadow))
        self.assertEqual(set(data["desktop"]["hyprland"]["shadow_tint"]), {"rgb", "alpha_active", "alpha_inactive"})


if __name__ == "__main__":
    unittest.main()
