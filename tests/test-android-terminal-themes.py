#!/usr/bin/env python3
# AI-hint: Android Terminal color import schema and SSOT projection checks.
# AI-related: tools/render-android-terminal-themes.py, usr/share/mios/mios.toml
import contextlib
import copy
import io
from pathlib import Path
import runpy
import tempfile
import tomllib
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
generator = runpy.run_path(str(ROOT / "tools/render-android-terminal-themes.py"))
render = generator["render"]
resolver = generator["mios_toml"]
ANSI = "black red green yellow blue magenta cyan white".split()


class AndroidTerminalThemes(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.data = resolver.vendor_tree(str(ROOT))

    def test_import_schema_and_colors(self):
        # The two complete themes in VmTerminalApp.apk use these exact tables.
        expected = {"primary": ["background", "foreground"], "normal": ANSI, "bright": ANSI,
                    "cursor": ["cursor", "text"], "selection": ["background", "text"]}
        primary = {}
        for mode in ("light", "dark"):
            with self.subTest(mode=mode):
                doc = tomllib.loads(render(self.data, mode))
                self.assertEqual(list(doc), ["name", "colors"])
                self.assertEqual(doc["name"], self.data["theme"]["terminal"]["scheme_name"] + " " + mode.title())
                colors = doc["colors"]
                self.assertEqual({k: list(v) for k, v in colors.items()}, expected)
                for table in colors.values():
                    for value in table.values():
                        self.assertRegex(value, r"^#[0-9a-fA-F]{6}$")
                base = self.data["colors"]
                overlay = self.data["theme"]["palette"][mode]
                merged = dict(base)
                for k, v in overlay.items():
                    if isinstance(v, str):
                        merged[k] = base[v[7:]] if v.startswith("colors.") else v
                primary[mode] = colors["primary"]
                self.assertEqual(primary[mode], dict(background=merged["bg"], foreground=merged["fg"]))
                for i, key in enumerate(ANSI):
                    self.assertEqual(colors["normal"][key], merged[f"ansi_{i}_{key}"])
                    self.assertEqual(colors["bright"][key], merged[f"ansi_{i+8}_bright_{key}"])
                self.assertEqual(colors["cursor"]["cursor"], merged["cursor"])
                self.assertEqual(colors["selection"]["background"], merged["muted"])
                for group, key in (("cursor", "cursor"), ("selection", "background")):
                    self.assertIn(colors[group]["text"], primary[mode].values())
                    self.assertNotEqual(colors[group][key], colors[group]["text"])
        self.assertNotEqual(primary["light"], primary["dark"])

    def test_named_palette_resolves_without_cross_mode_leaks(self):
        data = copy.deepcopy(self.data)
        data["theme"]["palette_name"] = "example"
        data["theme"]["palettes"] = {
            "example": {"bg": "#131357", "fg": "#F8F8FA", "ansi_2_green": "#143C5F",
                        "light": {"bg": "colors.fg", "fg": "colors.bg", "ansi_2_green": "#289446"}}}
        resolver.apply_named_palette(data)
        before = copy.deepcopy(data)
        light = tomllib.loads(render(data, "light"))["colors"]
        dark = tomllib.loads(render(data, "dark"))["colors"]
        self.assertEqual(light["primary"], {"background": "#F8F8FA", "foreground": "#131357"})
        self.assertEqual(dark["primary"], {"background": "#131357", "foreground": "#F8F8FA"})
        self.assertEqual((light["normal"]["green"], dark["normal"]["green"]), ("#289446", "#143C5F"))
        self.assertEqual(data, before)

    def test_unsupported_mode_missing_slot_bad_reference_and_markup_are_rejected(self):
        with self.assertRaises(ValueError):
            render(self.data, "auto")
        for value in (None, "colors.missing", "#ABC", False, '#F0F0F0"\n[other]'):
            data = copy.deepcopy(self.data)
            data["theme"]["palette"]["dark"]["ansi_9_bright_red"] = value
            with self.subTest(value=value), self.assertRaisesRegex(ValueError, "ansi_9_bright_red"):
                render(data, "dark")

    def test_write_check_and_no_partial_write_on_invalid_light(self):
        with tempfile.TemporaryDirectory() as folder, contextlib.redirect_stdout(io.StringIO()), \
                contextlib.redirect_stderr(io.StringIO()):
            main = generator["main"]
            args = ["--out", folder]
            self.assertEqual(main(args), 0)
            self.assertEqual(main(args + ["--check"]), 0)
            path = Path(folder) / "MiOS-Dark.toml"
            path.write_text("existing\n")
            self.assertEqual(main(args + ["--check"]), 1)
            self.assertEqual(path.read_text(), "existing\n")
            invalid = copy.deepcopy(self.data)
            invalid["theme"]["palette"]["light"]["bg"] = "broken"
            with patch.object(resolver, "vendor_tree", return_value=invalid):
                self.assertEqual(main(args), 1)
            self.assertEqual(path.read_text(), "existing\n")


if __name__ == "__main__":
    unittest.main()
