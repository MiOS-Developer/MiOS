#!/usr/bin/env python3
# AI-hint: Automated unit test suite for multi-surface live theme rendering and DBus/socket broadcast (task_443, task_444).
# AI-doc: usr/share/doc/mios/manual/ch68-living-wallpaper-shaders-and-ssot-theme-engine.md
from __future__ import annotations

import configparser
import importlib.machinery
import importlib.util
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

_HERE = os.path.dirname(os.path.abspath(__file__))
_ROOT = os.path.normpath(os.path.join(_HERE, ".."))
_RENDER_BIN = os.path.join(_ROOT, "usr", "libexec", "mios", "mios-theme-render")
_BROADCAST_BIN = os.path.join(_ROOT, "usr", "libexec", "mios", "mios-theme-broadcast")
_loader = importlib.machinery.SourceFileLoader("mios_theme_live_render", _RENDER_BIN)
_spec = importlib.util.spec_from_loader(_loader.name, _loader)
_theme = importlib.util.module_from_spec(_spec)
_loader.exec_module(_theme)


class TestThemeLiveRender(unittest.TestCase):
    """Validates mios-theme-render and mios-theme-broadcast."""

    def test_library_path_and_layered_palette(self):
        self.assertEqual(_theme._LIB, os.path.join(_ROOT, "usr", "lib", "mios"))
        with mock.patch.object(_theme.mios_toml, "load_merged", return_value={"colors": {"bg": "#123456"}}):
            self.assertEqual(_theme.resolve_colors()["bg"], "#123456")

    def test_modern_gtk_palette_and_negative_control(self):
        palette = _theme.mios_toml.colors({"colors": {"bg": "#123456", "accent": "#654321"}})
        css = _theme.render_gtk_css(palette)
        needle = "--window-bg-color: #123456;"
        self.assertIn(needle, css)
        self.assertIn("--accent-bg-color: #654321;", css)
        with self.assertRaises(AssertionError):
            self.assertIn(needle, css.replace(needle, "--window-bg-color: #000000;"))
        self.assertNotIn(":root", _theme.render_gtk_css(palette, edge_import=False))

    def test_glass_uses_ssot_background_without_fading_foreground(self):
        palette = _theme.mios_toml.colors({"colors": {"bg": "#123456", "fg": "#ABCDEF"}})
        css = _theme.render_gtk_css(palette, opacity=0.5)
        self.assertIn("--window-bg-color: rgba(18, 52, 86, 0.5);", css)
        self.assertIn("--window-fg-color: #ABCDEF;", css)
        for role in ("view", "dialog", "popover", "sidebar", "secondary-sidebar", "headerbar-backdrop"):
            name = role + "-color" if role.endswith("backdrop") else role + "-bg-color"
            self.assertIn("--" + name + ": rgba(18, 52, 86, 0.5);", css)
        self.assertIn("--dialog-fg-color: #ABCDEF;", css)
        self.assertIn("--window-bg-color: #123456;", _theme.render_gtk_css(palette, opacity=1))

    def test_flatpak_projection_preserves_user_css_and_settings(self):
        with tempfile.TemporaryDirectory() as temp:
            home = Path(temp)
            host = home / ".config"
            app = home / ".var/app/org.gnome.Epiphany/config"
            gtk = app / "gtk-4.0"
            gtk.mkdir(parents=True)
            (gtk / "gtk.css").write_text("label { font-weight: bold; }\n")
            (gtk / "settings.ini").write_text("[Settings]\ngtk-enable-animations=false\n")
            data = {"desktop": {"hyprland": {"config": {"decoration": {"rounding": 28}}}},
                    "appearance": {"gtk_theme": "operator-dark", "icon_theme": "Operator-Icons"}, "theme": {
                "font": {"family": "Operator Font", "size": 14},
                "shell": {"top_height_px": 28, "inset_px": 6, "notification_opacity_pct": 92},
                "cursor_linux": {"theme": "Operator-Cursor", "size": 32}}}
            expand = lambda value: str(home) + value[1:] if value.startswith("~") else value
            with mock.patch.object(_theme.os.path, "expanduser", side_effect=expand), \
                 mock.patch.dict(os.environ, {"XDG_CONFIG_HOME": str(host)}), \
                 mock.patch.object(_theme.mios_toml, "load_merged", return_value=data):
                roots = _theme.config_dirs("org.gnome.Epiphany")
                _theme.apply_gtk(_theme.mios_toml.colors(data), roots=roots)
                _theme.apply_gtk(_theme.mios_toml.colors(data), roots=roots)
            css = (gtk / "gtk.css").read_text()
            self.assertEqual(css.count('@import url("mios-colors.css");'), 1)
            self.assertIn("label { font-weight: bold; }", css)
            settings = configparser.ConfigParser()
            settings.read(gtk / "settings.ini")
            self.assertEqual(settings["Settings"]["gtk-font-name"], "Operator Font 14")
            self.assertEqual(settings["Settings"]["gtk-icon-theme-name"], "Operator-Icons")  # [appearance].icon_theme
            self.assertEqual(settings["Settings"]["gtk-cursor-theme-size"], "32")
            self.assertEqual(settings["Settings"]["gtk-enable-animations"], "false")
            self.assertTrue((host / "gtk-3.0/mios-colors.css").is_file())

    def test_qt_activation_preserves_settings_and_uses_requested_roots(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp) / "config"
            qt = root / "qt6ct"
            qt.mkdir(parents=True)
            config = qt / "qt6ct.conf"
            config.write_text("[Interface]\ncursor_flash_time=900\n")
            colors = _theme.mios_toml.colors({"colors": {"bg": "#123456"}})
            _theme.apply_qt(colors, roots=[str(root)])
            settings = configparser.ConfigParser()
            settings.read(config)
            self.assertEqual(settings["Appearance"]["custom_palette"], "true")
            self.assertEqual(settings["Interface"]["cursor_flash_time"], "900")
            self.assertEqual(settings["Interface"]["stylesheets"], str(qt / "qss/mios.qss"))
            palette = Path(settings["Appearance"]["color_scheme_path"])
            self.assertIn("#123456", palette.read_text())
            self.assertTrue((root / "qt5ct/qt5ct.conf").exists())
            dry = Path(temp) / "dry"
            _theme.apply_qt(colors, dry_run=True, roots=[str(dry)])
            self.assertFalse(dry.exists())


    def test_qt_fonts_and_icons_follow_ssot_for_both_majors(self):
        data = _theme.mios_toml.vendor_tree(_ROOT)
        data["theme"]["font"].update(family="Operator Font", size=15.5, weight="bold")
        data["appearance"]["qt_icon_theme"] = "Operator-Icons"
        with tempfile.TemporaryDirectory() as temp, mock.patch.object(_theme.mios_toml, "load_merged", return_value=data):
            _theme.apply_qt(_theme.mios_toml.colors(data), roots=[temp])
            for toolkit in ("qt5ct", "qt6ct"):
                config = configparser.ConfigParser(interpolation=None)
                config.read(Path(temp) / toolkit / (toolkit + ".conf"))
                self.assertEqual(config["Appearance"]["icon_theme"], "Operator-Icons")
                self.assertEqual(config["Fonts"]["general"], '"Operator Font,15.5,-1,5,75,0,0,0,0,0"')
                self.assertEqual(config["Fonts"]["fixed"], '"Operator Font,15.5,-1,5,75,0,0,0,1,0"')

    def test_qt_font_rejects_invalid_values_before_writing(self):
        base = {"family": "Fixture", "size": 12, "weight": "normal"}
        for field, value in (("family", "bad,name"), ("family", ""), ("size", 0),
                             ("size", True), ("size", float("nan")), ("weight", "invented")):
            with self.subTest(field=field, value=value), self.assertRaises(ValueError):
                _theme.render_qt_font(dict(base, **{field: value}))
        self.assertEqual(_theme.render_qt_font(dict(base, weight=400)), "Fixture,12,-1,5,50,0,0,0,0,0")

    def test_shared_radius_reaches_toolkits_and_rejects_invalid_values(self):
        palette = _theme.mios_toml.colors({"colors": {"bg": "#123456"}})
        for gtk4 in (True, False):
            self.assertIn("border-radius: 28px;", _theme.render_gtk_css(palette, edge_import=gtk4, radius=28))
            self.assertIn("border-radius: 0px;", _theme.render_gtk_css(palette, edge_import=gtk4, radius=0))
            for invalid in (-1, True, 2.5):
                with self.assertRaisesRegex(ValueError, "Surface radius"):
                    _theme.render_gtk_css(palette, edge_import=gtk4, radius=invalid)
        data = _theme.mios_toml.vendor_tree(_ROOT)
        data["theme"]["shell"]["top_height_px"] = 40
        self.assertIn("border-radius: 20px;", _theme.render_qt_qss(palette, data))  # half of a bar, or Qt draws square corners
        self.assertIn(f"border-radius: {min(28, 40 // 2 + data['theme']['shell']['inset_px'])}px;", _theme.render_qt_qss(palette, data))

    def test_text_stays_readable_in_every_toolkit(self):
        """The accent is made for backgrounds: as text on a MiOS window it could not be read."""
        data = _theme.mios_toml.vendor_tree(_ROOT)
        colors = _theme.mios_toml.colors(data)

        def contrast(one, other):
            values = []
            for colour in (one, other):
                parts = [int(colour[i:i + 2], 16) / 255 for i in (1, 3, 5)]
                values.append(sum(w * (c / 12.92 if c <= 0.04045 else ((c + 0.055) / 1.055) ** 2.4)
                                  for w, c in zip((0.2126, 0.7152, 0.0722), parts)))
            return (max(values) + 0.05) / (min(values) + 0.05)

        gtk4 = _theme.render_gtk_css(colors)
        self.assertNotIn("--accent-color:", gtk4)  # libadwaita makes the text shade from the background
        self.assertNotIn("@define-color accent_color", gtk4)
        self.assertLess(contrast(colors["accent"], colors["bg"]), 3)  # what the old files used for text
        gtk3 = dict(line.removeprefix("@define-color ").rstrip(";").split(" ", 1)
                    for line in _theme.render_gtk_css(colors, edge_import=False).splitlines() if line.startswith("@define-color "))
        self.assertIn("--standalone-color-oklab: max(l, 0.85) a b;", gtk4)  # also in light mode: the window keeps its colour
        self.assertIn("--standalone-color-oklab: min(l, 0.5) a b;", _theme.render_gtk_css({**colors, "bg": "#F0F0F0"}))
        data["theme"]["mode"] = "light"
        kde = _theme.render_kde_colors(colors, data)
        for name, colour, ground in (
                *((role, gtk3[f"{role}_color"], colors["bg"]) for role in ("accent", "success", "warning", "error", "destructive")),
                *((f"{role} button", gtk3[f"{role}_fg_color"], gtk3[f"{role}_bg_color"]) for role in ("accent", "warning")),
                *((f"KDE {key}", kde["Colors:Window"][key], colors["bg"]) for key in kde["Colors:Window"] if key.startswith("Foreground")),
                ("KDE selection", kde["Colors:Selection"]["ForegroundNormal"], kde["Colors:Selection"]["BackgroundNormal"])):
            with self.subTest(name):
                self.assertGreaterEqual(contrast(colour, ground), 4)

    def test_a_dialog_hides_the_text_of_its_window(self):
        data = _theme.mios_toml.vendor_tree(_ROOT)
        with tempfile.TemporaryDirectory() as temp, mock.patch.object(_theme.mios_toml, "load_merged", return_value=data):
            _theme.apply_gtk(_theme.mios_toml.colors(data), roots=[temp])
            css = (Path(temp) / "gtk-4.0/mios-colors.css").read_text()
        self.assertRegex(css, r"floating-sheet > sheet, bottom-sheet > sheet \{ background-color: rgba\(40, 34, 98, 0\.92\); \}")

    def test_new_users_start_with_the_current_files(self):
        data, skel = _theme.mios_toml.vendor_tree(_ROOT), Path(_ROOT) / "etc/skel/.config"
        with tempfile.TemporaryDirectory() as temp, mock.patch.object(_theme.mios_toml, "load_merged", return_value=data):
            _theme.apply_gtk(_theme.mios_toml.colors(data), roots=[temp])
            for name in (f"gtk-{v}/{f}" for v in ("3.0", "4.0") for f in ("mios-colors.css", "settings.ini")):
                self.assertEqual(*(sorted((root / name).read_text().splitlines()) for root in (skel, Path(temp))),
                                 f"{name}: run mios-theme-render --gtk --config-root etc/skel/.config")

    def test_kde_programs_and_qt_share_one_colour_scheme(self):
        data = _theme.mios_toml.vendor_tree(_ROOT)
        data["colors"]["bg"] = "#123456"
        with tempfile.TemporaryDirectory() as temp, mock.patch.object(_theme.mios_toml, "load_merged", return_value=data):
            (Path(temp) / "kdeglobals").write_text("[KDE]\nSingleClick=false\n[Colors:Window]\nBackgroundNormal=1,2,3\n")
            _theme.apply_qt(_theme.mios_toml.colors(data), roots=[temp])
            files = [Path(temp) / "kdeglobals", *(Path(temp) / f"{t}/colors/MiOS.colors" for t in ("qt5ct", "qt6ct"))]
            for path in files:
                ini = configparser.RawConfigParser(delimiters=("=",))
                ini.optionxform = str
                ini.read(path)
                self.assertEqual(ini["Colors:Window"]["BackgroundNormal"], "#123456", path)
            self.assertIn("SingleClick=false", files[0].read_text())

    def test_a_damaged_settings_file_does_not_stop_the_login(self):
        data = _theme.mios_toml.vendor_tree(_ROOT)
        with tempfile.TemporaryDirectory() as temp, mock.patch.object(_theme.mios_toml, "load_merged", return_value=data):
            kde = Path(temp) / "kdeglobals"
            kde.write_text("OfNoGroup=1\n[KDE]\nSingleClick=false\n")
            _theme.apply_qt(_theme.mios_toml.colors(data), roots=[temp])
            self.assertRegex(kde.read_text(), r"\AOfNoGroup=1\n[\s\S]*SingleClick=false")
            kde.write_bytes(b"[KDE]\nName=\xff\xfe\n")
            _theme.apply_qt(_theme.mios_toml.colors(data), roots=[temp])
            self.assertIn("ColorScheme=MiOS", kde.read_text())
            self.assertEqual(Path(f"{kde}.unreadable").read_bytes(), b"[KDE]\nName=\xff\xfe\n")

    def test_the_window_that_asks_what_to_share_has_the_mios_look(self):
        data = _theme.mios_toml.vendor_tree(_ROOT)
        data["theme"].update(acrylic=True, opacity=50)
        with tempfile.TemporaryDirectory() as temp, mock.patch.object(_theme.mios_toml, "load_merged", return_value=data):
            _theme.apply_qt({**_theme.mios_toml.colors(data), "bg": "#123456"}, roots=[temp])
            conf = (Path(temp) / "hypr/hyprtoolkit.conf").read_text()
        self.assertIn("background = rgba(12345680)\n", conf)
        self.assertIn(f"font_family = {data['theme']['font']['family']}\n", conf)

    def test_qt_programs_keep_room_for_text_and_icons(self):
        """A button of 28 px showed one of its three dots, a table cell cut its text off while it was edited."""
        data = _theme.mios_toml.vendor_tree(_ROOT)
        colors = _theme.mios_toml.colors(data)
        qss = _theme.render_qt_qss(colors, data)
        self.assertRegex(qss, r'QPushButton\[text="\.\.\."\] \{[^}]*padding: 0;')
        self.assertRegex(qss, r"QAbstractItemView QLineEdit[^{]*\{[^}]*padding: 0;")
        # Qt draws symbolic icons as they are: light ones on the indigo window, dark ones on a light window.
        self.assertEqual(_theme.qt_icon_theme(colors, data), "breeze-dark")
        self.assertEqual(_theme.qt_icon_theme({**colors, "bg": "#F0F0F0"}, data), "breeze")

    def test_dark_or_light_is_one_setting(self):
        data = _theme.mios_toml.vendor_tree(_ROOT)
        data["theme"]["mode"] = "light"
        with tempfile.TemporaryDirectory() as temp, mock.patch.object(_theme.mios_toml, "load_merged", return_value=data):
            gtk4 = Path(temp) / "gtk-4.0"
            gtk4.mkdir()
            (gtk4 / "settings.ini").write_text("[Settings]\ngtk-application-prefer-dark-theme = 1\n")
            _theme.apply_gtk(_theme.mios_toml.colors(data), roots=[temp])
            texts = [(Path(temp) / f"gtk-{v}/settings.ini").read_text() for v in ("4.0", "3.0")]
        self.assertIn("gtk-interface-color-scheme=light", texts[0])
        self.assertNotIn("prefer-dark-theme", texts[0])  # libadwaita calls it unsupported
        self.assertIn("gtk-application-prefer-dark-theme=0", texts[1])
        self.assertIn("gtk-theme-name=adw-gtk3\n", texts[1])
        settings = _theme.desktop_settings(data)
        self.assertEqual((settings["color-scheme"], settings["gtk-theme"]), ("'prefer-light'", "'adw-gtk3'"))

    def test_pages_on_the_mios_background_take_the_side_that_is_readable_on_it(self):
        """In light mode a site would put dark text on the indigo page."""
        loader = importlib.machinery.SourceFileLoader("dotfiles_render", os.path.join(_ROOT, "usr/libexec/mios/mios-dotfiles-render"))
        dotfiles = importlib.util.module_from_spec(importlib.util.spec_from_loader(loader.name, loader))
        loader.exec_module(dotfiles)
        data = _theme.mios_toml.vendor_tree(_ROOT)
        data["theme"]["mode"] = "light"
        for bg, wanted in (("#282262", "dark 1 0"), ("#F0F0F0", "light 0 1")):
            text = dotfiles._render_text("@MIOS:ground.scheme@ @MIOS:ground.dark@ @MIOS:ground.light@", {"bg": bg}, data)
            self.assertEqual(text, wanted)

    def test_the_accent_the_portal_hands_out_follows_the_palette(self):
        wanted = {"#1A407F": "blue", "#3584E4": "blue", "#2190A4": "teal", "#3A944A": "green", "#C88800": "yellow", "#ED5B00": "orange",
                  "#E62D42": "red", "#D56199": "pink", "#9141AC": "purple", "#6F8396": "slate"}  # libadwaita's own nine
        self.assertEqual({colour: _theme.accent_name(colour) for colour in wanted}, wanted)

    @unittest.skipUnless(shutil.which("gsettings"), "gsettings is not installed")
    def test_running_programs_get_a_changed_setting(self):
        """gsettings, systemctl and hyprctl are stand-ins: only what differs is written, and the session's own settings are not touched."""
        data = _theme.mios_toml.vendor_tree(_ROOT)
        with tempfile.TemporaryDirectory() as temp, mock.patch.object(_theme.mios_toml, "load_merged", return_value=data):
            log = Path(temp) / "log"
            for name in ("gsettings", "systemctl", "hyprctl"):
                tool = Path(temp) / name
                tool.write_text(f'#!/bin/sh\n[ "$1 $3" = "get color-scheme" ] && echo "\'prefer-dark\'"\n'
                                f'[ "$1" = get ] || echo "{name} $*" >> "{log}"\n')
                tool.chmod(0o755)
            with mock.patch.dict(os.environ, {"PATH": f"{temp}:/usr/bin"}):
                self.assertTrue(_theme.apply_settings(dry_run=True))
                self.assertFalse(log.exists())
                changed = _theme.apply_settings()
            calls = log.read_text()
        self.assertIn("accent-color='blue'", changed)
        self.assertIn("gsettings set org.gnome.desktop.interface font-name", calls)
        self.assertNotIn("color-scheme", calls)
        self.assertIn(f"XCURSOR_THEME={data['theme']['cursor_linux']['theme']}", calls)

    def test_flatpak_id_rejects_path_escape(self):
        with self.assertRaisesRegex(ValueError, "Invalid Flatpak"):
            _theme.config_dirs("../outside/target")

    def test_binaries_exist_and_executable(self):
        self.assertTrue(os.path.isfile(_RENDER_BIN), f"Missing {_RENDER_BIN}")
        self.assertTrue(os.access(_RENDER_BIN, os.X_OK), f"Not executable {_RENDER_BIN}")
        self.assertTrue(os.path.isfile(_BROADCAST_BIN), f"Missing {_BROADCAST_BIN}")
        self.assertTrue(os.access(_BROADCAST_BIN, os.X_OK), f"Not executable {_BROADCAST_BIN}")

    def test_theme_render_dry_run_json(self):
        res = subprocess.run(
            [sys.executable, _RENDER_BIN, "--dry-run", "--json"],
            capture_output=True,
            text=True,
            check=True,
        )
        data = json.loads(res.stdout)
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
        res = subprocess.run(
            [sys.executable, _BROADCAST_BIN, "--dry-run", "--json"],
            capture_output=True,
            text=True,
            check=True,
        )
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


def main() -> int:
    suite = unittest.TestLoader().loadTestsFromTestCase(TestThemeLiveRender)
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    return 0 if result.wasSuccessful() else 1


if __name__ == "__main__":
    sys.exit(main())
