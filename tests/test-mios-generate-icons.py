#!/usr/bin/env python3
# AI-hint: Proves the icon emitter consumes mios-sync-theme's shared palette projection, preserves the old SVG golden, and honors a layered accent override offline.
# AI-related: src/mios-rs/mios-runtime/src/port/mios_generate_icons.rs, tools/lib/miosd.sh, usr/libexec/mios/mios-sync-theme, usr/lib/mios/mios_toml.py, tests/golden/mios-generate-icons.json
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
SYNC_THEME = ROOT / "usr/libexec/mios/mios-sync-theme"
MIOSD = ROOT / "tools/lib/miosd.sh"
GOLDEN = ROOT / "tests/golden/mios-generate-icons.json"
VENDOR = ROOT / "usr/share/mios/mios.toml"


def icon_inventory(root: Path) -> dict:
    files, symlinks = {}, {}
    for path in sorted(root.rglob("*")):
        relative = path.relative_to(root).as_posix()
        if path.is_symlink():
            symlinks[relative] = os.readlink(path)
        elif path.is_file():
            files[relative] = hashlib.sha256(path.read_bytes()).hexdigest()
    return {"files": files, "symlinks": symlinks}


class GenerateIconsPaletteTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="mios-icons-palette-")
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.host = self.root / "host.toml"
        self.user = self.root / "user.toml"
        self.host.write_text("", encoding="utf-8")
        self.user.write_text("", encoding="utf-8")
        for name in ("vendor.d", "host.d", "user.d"):
            (self.root / name).mkdir()
        self.run_index = 0
        self.env = {
            "PATH": os.pathsep.join((str(Path(sys.executable).parent), "/usr/bin", "/bin")),
            "HOME": str(self.root / "home"),
            "XDG_CONFIG_HOME": str(self.root / "config"),
            "MIOS_VENDOR_TOML": str(VENDOR),
            "MIOS_HOST_TOML": str(self.host),
            "MIOS_USER_TOML": str(self.user),
            "MIOS_VENDOR_TOML_D": str(self.root / "vendor.d"),
            "MIOS_HOST_TOML_D": str(self.root / "host.d"),
            "MIOS_USER_TOML_D": str(self.root / "user.d"),
            "MIOS_DB_AUTHORITATIVE": "0",
            "MIOS_RESOLVER_NATIVE": "0",
            "MIOS_GEN": "/usr/bin/true",
        }
        for name in ("MIOS_MIOSD_BIN", "MIOS_NATIVE_BIN_DIR"):
            if name in os.environ:
                self.env[name] = os.environ[name]

    def generate_icons(self, env):
        result = subprocess.run(["bash", str(MIOSD), "mios-generate-icons"], env=env,
                                capture_output=True, text=True, check=False)
        if result.returncode == 127:
            self.skipTest(result.stderr.strip())
        return result

    def generate(self, host_text=""):
        self.run_index += 1
        run_root = self.root / f"run-{self.run_index}"
        theme_dir = run_root / "theme"
        icon_dir = run_root / "icons"
        run_root.mkdir()
        self.host.write_text(host_text, encoding="utf-8")
        engine = run_root / "mios-dotfiles-render"
        engine.write_text(f'#!/bin/sh\nexec bash "{MIOSD}" mios-dotfiles-render "$@"\n', encoding="utf-8")
        engine.chmod(0o755)
        sync_env = dict(self.env, MIOS_THEME_OUT_DIR=str(theme_dir), MIOS_DOTFILES_RENDER=str(engine))
        projected = subprocess.run(
            ["bash", str(SYNC_THEME), "--bridge-only"], env=sync_env,
            capture_output=True, text=True, check=False,
        )
        if projected.returncode == 127:
            self.skipTest(projected.stderr.strip())
        self.assertEqual(0, projected.returncode, projected.stdout + projected.stderr)
        theme_json = theme_dir / "theme.json"
        self.assertTrue(theme_json.is_file(), projected.stdout + projected.stderr)
        icon_env = dict(self.env, MIOS_THEME_JSON=str(theme_json), MIOS_ICON_DIR=str(icon_dir),
                        MIOS_TOML=str(VENDOR))
        emitted = self.generate_icons(icon_env)
        self.assertEqual(0, emitted.returncode, emitted.stdout + emitted.stderr)
        self.assertTrue(icon_dir.is_relative_to(self.root))
        self.assertTrue(icon_dir.is_dir())
        self.icon_dir = icon_dir
        return json.loads(theme_json.read_text(encoding="utf-8")), icon_inventory(icon_dir)

    def test_default_resolved_palette_matches_prechange_icon_golden(self):
        _, inventory = self.generate()
        self.assertEqual(json.loads(GOLDEN.read_text(encoding="utf-8")), inventory)

    def test_layered_accent_override_flows_from_shared_resolver_into_icons(self):
        default_theme, default_icons = self.generate()
        accent = "#C248A6"
        theme, icons = self.generate(f'[colors]\naccent = "{accent}"\n')
        self.assertNotEqual(default_theme["accent"], accent)
        self.assertEqual(accent, theme["accent"])
        self.assertIn('stroke="#C248A6"',
                      (self.icon_dir / "apps/scalable/mios-auditor.svg").read_text(encoding="utf-8"))
        self.assertIn('fill="#612453"',
                      (self.icon_dir / "apps/scalable/mios-auditor.svg").read_text(encoding="utf-8"))
        self.assertIn('fill="#612453"',
                      (self.icon_dir / "apps/scalable/hwinfo.svg").read_text(encoding="utf-8"))
        changed = {path for path, digest in icons["files"].items() if default_icons["files"].get(path) != digest}
        self.assertEqual({"apps/scalable/mios-auditor.svg", "apps/scalable/hwinfo.svg"}, changed)
        self.assertEqual(default_icons["symlinks"], icons["symlinks"])

    def test_synthetic_resolved_palette_is_used_offline(self):
        palette = {
            "bg": "#102030", "fg": "#F0E0D0", "accent": "#C248A6",
            "cursor": "#D4A98F", "success": "#708F85", "warning": "#D4A98F",
            "error": "#BA8589", "muted": "#A6A1A5", "subtle": "#B7C9D7",
        }
        theme_json = self.root / "synthetic-theme.json"
        theme_json.write_text(json.dumps(palette), encoding="utf-8")
        output = self.root / "synthetic-icons"
        env = dict(self.env, MIOS_THEME_JSON=str(theme_json), MIOS_ICON_DIR=str(output),
                   MIOS_TOML=str(VENDOR))
        result = self.generate_icons(env)
        self.assertEqual(0, result.returncode, result.stdout + result.stderr)
        svg = (output / "apps/scalable/mios-auditor.svg").read_text(encoding="utf-8")
        self.assertIn('stroke="#C248A6"', svg)
        self.assertIn('fill="#612453"', svg)
        self.assertTrue(output.is_relative_to(self.root))

    def test_missing_resolved_palette_fails_without_reading_available_toml(self):
        output = self.root / "must-not-be-created"
        env = dict(self.env, MIOS_THEME_JSON=str(self.root / "missing-theme.json"),
                   MIOS_ICON_DIR=str(output), MIOS_TOML=str(VENDOR))
        result = self.generate_icons(env)
        self.assertNotEqual(0, result.returncode)
        self.assertIn("cannot load resolved palette", result.stderr)
        self.assertFalse(output.exists())


if __name__ == "__main__":
    unittest.main()
