# AI-hint: Synthetic regression check for bounded mios_toml loading by mios-theme-render in source and installed FHS layouts.
# AI-related: usr/libexec/mios/mios-theme-render, usr/lib/mios/mios_toml.py

import importlib.machinery
import importlib.util
from pathlib import Path
import shutil
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
RENDER = ROOT / "usr/libexec/mios/mios-theme-render"
LIBRARY = ROOT / "usr/lib/mios/mios_toml.py"
ALIASES = ROOT / "usr/share/mios/reference/alias-derivation.tsv"


def load_renderer(path):
    loader = importlib.machinery.SourceFileLoader("mios_theme_render_import_check", str(path))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module


class ThemeRendererImportCheck(unittest.TestCase):
    def test_source_and_installed_layouts_leave_sys_path_unchanged_and_render_identically(self):
        original_path = list(sys.path)
        source = load_renderer(RENDER)
        with tempfile.TemporaryDirectory() as temp:
            installed = Path(temp)
            (installed / "usr/libexec/mios").mkdir(parents=True)
            (installed / "usr/lib/mios").mkdir(parents=True)
            shutil.copy2(RENDER, installed / "usr/libexec/mios/mios-theme-render")
            shutil.copy2(LIBRARY, installed / "usr/lib/mios/mios_toml.py")
            (installed / "usr/share/mios/reference").mkdir(parents=True)
            shutil.copy2(ALIASES, installed / "usr/share/mios/reference/alias-derivation.tsv")
            deployed = load_renderer(installed / "usr/libexec/mios/mios-theme-render")

        self.assertEqual(sys.path, original_path)
        palette = {"bg": "#123456", "fg": "#abcdef", "accent": "#654321"}
        source_bytes = source.render_gtk_css(palette).encode("utf-8")
        self.assertEqual(deployed.render_gtk_css(palette).encode("utf-8"), source_bytes)
        self.assertEqual(source.render_gtk_css(palette).encode("utf-8"), source_bytes)


if __name__ == "__main__":
    unittest.main()
