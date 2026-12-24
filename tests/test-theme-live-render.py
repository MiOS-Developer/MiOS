#!/usr/bin/env python3
# AI-hint: Automated unit test suite for multi-surface live theme rendering and DBus/socket broadcast (task_443, task_444).
# AI-doc: usr/share/doc/mios/manual/ch68-living-wallpaper-shaders-and-ssot-theme-engine.md
from __future__ import annotations

import configparser
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
MIOSD = ROOT / "tools/lib/miosd.sh"
RENDER_BIN = ROOT / "usr/libexec/mios/mios-theme-render"
BROADCAST_BIN = ROOT / "usr/libexec/mios/mios-theme-broadcast"
VENDOR = """
[colors]
bg = "#123456"
fg = "#ABCDEF"
accent = "#654321"
[desktop.hyprland.config.decoration]
rounding = 28
[appearance]
gtk_theme = "operator-dark"
icon_theme = "Operator-Icons"
[theme]
acrylic = false
opacity = 100
[theme.font]
family = "Operator Font"
size = 14
weight = "normal"
[theme.cursor_linux]
theme = "Operator-Cursor"
size = 32
"""


def ini(path):
    config = configparser.ConfigParser(interpolation=None)
    config.read(path)
    return config


class TestThemeLiveRender(unittest.TestCase):
    """Validates mios-theme-render and mios-theme-broadcast."""

    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.temp = Path(temp.name)
        self.home = self.temp / "home"
        self.out = self.temp / "out"

    def env(self, root):
        env = {k: v for k, v in os.environ.items()
               if not k.startswith("MIOS_") or k in ("MIOS_MIOSD_BIN", "MIOS_NATIVE_BIN_DIR")}
        return dict(env, HOME=str(self.home), XDG_CONFIG_HOME=str(self.home / ".config"), MIOS_TOML_ROOT=str(root),
                    MIOS_HOST_TOML=str(self.temp / "host.toml"))

    def run_render(self, *args, root=None, edit=None):
        """Run the tool on `root`, or on a root whose vendor file is VENDOR with (old, new) replaced."""
        if root is None:
            root = self.temp / "root"
            vendor = root / "usr/share/mios/mios.toml"
            vendor.parent.mkdir(parents=True, exist_ok=True)
            if edit:
                self.assertIn(edit[0], VENDOR)
            vendor.write_text(VENDOR.replace(*edit) if edit else VENDOR)
        res = subprocess.run([str(MIOSD), "mios-theme-render", *map(str, args)], env=self.env(root),
                             capture_output=True, text=True)
        if res.returncode == 127:
            self.skipTest(res.stderr.strip())
        return res

    def render(self, *args, **kw):
        res = self.run_render(*args, **kw)
        self.assertEqual(res.returncode, 0, res.stderr)
        return res.stdout

    def css(self, gtk="gtk-4.0", **kw):
        self.render("--gtk", "--config-root", self.out, **kw)
        return (self.out / gtk / "mios-colors.css").read_text()

    def test_layered_palette(self):
        (self.temp / "host.toml").write_text('[colors]\nbg = "#765432"\n')
        colors = json.loads(self.render("--gtk", "--dry-run", "--json"))["colors"]
        self.assertEqual((colors["bg"], colors["accent"]), ("#765432", "#654321"))

    def test_source_and_installed_roots_render_identically(self):
        installed = self.temp / "installed"
        vendor = installed / "usr/share/mios/mios.toml"
        vendor.parent.mkdir(parents=True)
        vendor.write_bytes((ROOT / "usr/share/mios/mios.toml").read_bytes())
        (installed / "usr/lib/mios").mkdir(parents=True)
        (installed / "usr/lib/mios/mios.d").symlink_to(ROOT / "usr/lib/mios/mios.d")
        self.assertEqual(self.css(root=installed), self.css(root=ROOT))

    def test_modern_gtk_palette(self):
        css = self.css()
        self.assertIn("--window-bg-color: #123456;", css)
        self.assertIn("--accent-bg-color: #654321;", css)
        self.assertNotIn(":root", self.css("gtk-3.0"))
        self.assertNotIn("--window-bg-color: #123456;", self.css(edit=("#123456", "#000000")))

    def test_glass_uses_ssot_background_without_fading_foreground(self):
        css = self.css(edit=("acrylic = false\nopacity = 100", "acrylic = true\nopacity = 50"))
        self.assertIn("--window-bg-color: rgba(18, 52, 86, 0.5);", css)
        self.assertIn("--window-fg-color: #ABCDEF;", css)
        for role in ("view", "dialog", "popover", "sidebar", "secondary-sidebar", "headerbar-backdrop"):
            name = role + "-color" if role.endswith("backdrop") else role + "-bg-color"
            self.assertIn("--" + name + ": rgba(18, 52, 86, 0.5);", css)
        self.assertIn("--dialog-fg-color: #ABCDEF;", css)
        self.assertIn("--window-bg-color: #123456;", self.css(edit=("acrylic = false", "acrylic = true")))

    def test_flatpak_projection_preserves_user_css_and_settings(self):
        gtk = self.home / ".var/app/org.gnome.Epiphany/config/gtk-4.0"
        gtk.mkdir(parents=True)
        (gtk / "gtk.css").write_text("label { font-weight: bold; }\n")
        (gtk / "settings.ini").write_text("[Settings]\ngtk-enable-animations=false\n")
        for _ in range(2):
            self.render("--gtk", "--flatpak", "org.gnome.Epiphany")
        css = (gtk / "gtk.css").read_text()
        self.assertEqual(css.count('@import url("mios-colors.css");'), 1)
        self.assertIn("label { font-weight: bold; }", css)
        settings = ini(gtk / "settings.ini")["Settings"]
        self.assertEqual(settings["gtk-font-name"], "Operator Font 14")
        self.assertEqual(settings["gtk-icon-theme-name"], "Operator-Icons")  # [appearance].icon_theme
        self.assertEqual(settings["gtk-cursor-theme-size"], "32")
        self.assertEqual(settings["gtk-enable-animations"], "false")
        self.assertTrue((self.home / ".config/gtk-3.0/mios-colors.css").is_file())

    def test_qt_activation_preserves_settings_and_uses_requested_roots(self):
        qt = self.out / "qt6ct"
        qt.mkdir(parents=True)
        (qt / "qt6ct.conf").write_text("[Interface]\ncursor_flash_time=900\n")
        self.render("--qt", "--config-root", self.out)
        settings = ini(qt / "qt6ct.conf")
        self.assertEqual(settings["Appearance"]["custom_palette"], "true")
        self.assertEqual(settings["Interface"]["cursor_flash_time"], "900")
        self.assertEqual(settings["Interface"]["stylesheets"], str(qt / "qss/mios.qss"))
        self.assertIn("#123456", Path(settings["Appearance"]["color_scheme_path"]).read_text())
        self.assertTrue((self.out / "qt5ct/qt5ct.conf").exists())
        dry = self.temp / "dry"
        self.render("--qt", "--dry-run", "--config-root", dry)
        self.assertFalse(dry.exists())

    def test_qt_fonts_and_icons_follow_ssot_for_both_majors(self):
        (self.temp / "host.toml").write_text(
            '[theme.font]\nfamily = "Operator Font"\nsize = 15.5\nweight = "bold"\n'
            '[appearance]\nicon_theme = "Operator-Icons"\n')
        self.render("--qt", "--config-root", self.out, root=ROOT)
        for toolkit in ("qt5ct", "qt6ct"):
            config = ini(self.out / toolkit / (toolkit + ".conf"))
            self.assertEqual(config["Appearance"]["icon_theme"], "Operator-Icons")
            self.assertEqual(config["Fonts"]["general"], '"Operator Font,15.5,-1,5,75,0,0,0,0,0"')
            self.assertEqual(config["Fonts"]["fixed"], '"Operator Font,15.5,-1,5,75,0,0,0,1,0"')

    def test_qt_font_rejects_invalid_values_before_writing(self):
        family, size, weight = 'family = "Operator Font"', "size = 14", 'weight = "normal"'
        for edit in ((family, 'family = "bad,name"'), (family, 'family = ""'), (size, "size = 0"),
                     (size, "size = true"), (size, "size = nan"), (weight, 'weight = "invented"')):
            with self.subTest(value=edit[1]):
                res = self.run_render("--qt", "--config-root", self.out, edit=edit)
                self.assertEqual(res.returncode, 1, res.stderr)
                self.assertIn("[theme.font]." + edit[1].split()[0], res.stderr)
                self.assertFalse(self.out.exists())
        self.render("--qt", "--config-root", self.out, edit=(weight, "weight = 400"))
        self.assertEqual(ini(self.out / "qt6ct/qt6ct.conf")["Fonts"]["general"],
                         '"Operator Font,14,-1,5,50,0,0,0,0,0"')

    def test_shared_radius_reaches_toolkits_and_rejects_invalid_values(self):
        for surface, sheet in (("--gtk", "gtk-4.0/mios-colors.css"), ("--qt", "qt6ct/qss/mios.qss")):
            for radius in (28, 0):
                self.render(surface, "--config-root", self.out, edit=("rounding = 28", f"rounding = {radius}"))
                self.assertIn(f"border-radius: {radius}px;", (self.out / sheet).read_text())
            for invalid in ("-1", "true", "2.5"):
                res = self.run_render(surface, "--config-root", self.out, edit=("rounding = 28", f"rounding = {invalid}"))
                self.assertEqual(res.returncode, 1, invalid)
                self.assertIn("Surface radius", res.stderr)

    def test_flatpak_id_rejects_path_escape(self):
        res = self.run_render("--gtk", "--flatpak", "../outside/target")
        self.assertEqual(res.returncode, 1)
        self.assertIn("Invalid Flatpak", res.stderr)

    def test_programs_are_installed(self):
        self.assertEqual(os.path.normpath(RENDER_BIN.parent / os.readlink(RENDER_BIN)), str(ROOT / "usr/bin/miosd"))
        self.assertTrue(BROADCAST_BIN.is_file(), f"Missing {BROADCAST_BIN}")
        self.assertTrue(os.access(BROADCAST_BIN, os.X_OK), f"Not executable {BROADCAST_BIN}")

    def test_theme_render_dry_run_json(self):
        data = json.loads(self.render("--dry-run", "--json", root=ROOT))
        self.assertEqual(data.get("status"), "success")
        self.assertTrue(data.get("dry_run"))

        colors = data.get("colors", {})
        self.assertIn("bg", colors)
        self.assertIn("fg", colors)
        self.assertIn("accent", colors)

        surfaces = data.get("surfaces", {})
        self.assertIn("gtk", surfaces)
        self.assertIn("qt", surfaces)
        self.assertIn("pty", surfaces)

        # Check GTK targets
        gtk_targets = surfaces["gtk"]
        self.assertTrue(any("gtk-4.0" in p for p in gtk_targets))
        self.assertTrue(any("gtk-3.0" in p for p in gtk_targets))

    def test_theme_broadcast_dry_run_json(self):
        # The broadcaster starts the renderer beside it, which in a checkout is a link with nothing behind it.
        self.run_render("--help")  # skips without a build
        installed = self.temp / "usr/libexec/mios"
        installed.mkdir(parents=True)
        (installed / BROADCAST_BIN.name).write_bytes(BROADCAST_BIN.read_bytes())
        renderer = installed / RENDER_BIN.name
        ran = self.temp / "ran"
        renderer.write_text(f'#!/bin/sh\n"{MIOSD}" mios-theme-render "$@" >"{ran}"\n')
        renderer.chmod(0o755)
        for name in ("lib", "share"):
            (self.temp / "usr" / name).symlink_to(ROOT / "usr" / name)
        res = subprocess.run([sys.executable, str(installed / BROADCAST_BIN.name), "--dry-run", "--json"],
                             env=self.env(ROOT), capture_output=True, text=True, check=True)
        data = json.loads(res.stdout)
        self.assertEqual(data.get("status"), "success")
        self.assertIn(data.get("color_scheme"), ["prefer-dark", "default"])
        self.assertTrue(data.get("is_dark"))

        dbus_res = data.get("dbus", {})
        self.assertEqual(dbus_res.get("color_scheme"), "prefer-dark")
        self.assertTrue(dbus_res.get("dry_run"))

        sock_res = data.get("wallpaper_socket", {})
        self.assertIn("mios-wallpaper", sock_res.get("socket_path", ""))
        self.assertTrue(sock_res.get("dry_run"))

        self.assertTrue(data.get("theme_render_triggered"))
        self.assertIn("Theme applied successfully (dry_run=True)", ran.read_text())


def main() -> int:
    suite = unittest.TestLoader().loadTestsFromTestCase(TestThemeLiveRender)
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    return 0 if result.wasSuccessful() else 1


if __name__ == "__main__":
    sys.exit(main())
