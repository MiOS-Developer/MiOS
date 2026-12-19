#!/usr/bin/env python3
# AI-hint: Every app a file role names in mios.toml is in [desktop].flatpaks, and a Hyprland session opens each common file type with it and leaves folders and archives alone. The programs and fonts the desktop uses are declared packages.
# AI-related: usr/share/mios/mios.toml [desktop] [mios-find.aliases], usr/share/applications/hyprland-mimeapps.list, etc/xdg/mimeapps.list
# AI-doc: usr/share/doc/mios/manual/tests.md
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[1]
LIST = ROOT / "usr/share/applications/hyprland-mimeapps.list"
SSOT = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
# [mios-find.aliases] role -> types its app has to open.
ROLES = {
    "editor": ["text/plain"],
    "photos": ["image/png", "image/jpeg"],
    "documents": ["application/pdf"],
    "video": ["video/mp4", "video/x-matroska"],
    "music": ["audio/mpeg", "audio/flac"],
}


def flatpak(alias):
    """The [desktop].flatpaks app id whose last component is the alias, as mios-apps names it."""
    ids = [ref.rsplit(":", 1)[-1] for ref in SSOT["desktop"]["flatpaks"]]
    return next((i for i in ids if i.rsplit(".", 1)[-1].lower() == alias), None)


class DefaultApps(unittest.TestCase):
    def test_every_file_role_names_an_app_mios_installs(self):
        aliases = SSOT["mios-find"]["aliases"]
        missing = {role: aliases[role] for role in ROLES if not flatpak(aliases[role])}
        self.assertEqual(missing, {})
        for entry in SSOT["desktop"]["app_types"]:
            if entry["type"] in ("editor", "media"):
                self.assertTrue(flatpak(entry["default"]), entry)

    def test_the_dock_pins_the_file_manager_mios_installs(self):
        files = [app["id"] for app in SSOT["desktop"]["apps"] if app.get("role") == "file-manager"]
        self.assertTrue(set(files) <= set(SSOT["theme"]["shell"]["dock_pinned"]), files)

    @unittest.skipUnless(shutil.which("gio"), "gio is not installed")
    def test_hyprland_opens_files_with_the_role_app(self):
        want = {mime: f"{flatpak(SSOT['mios-find']['aliases'][role])}.desktop"
                for role, types in ROLES.items() for mime in types}
        want.update(dict.fromkeys(("application/vnd.microsoft.portable-executable", "application/x-ms-dos-executable",
                                   "application/x-msdownload", "application/x-msi"), "mios-winapp.desktop"))
        # Zen exports these types too, and sorts first without a default list.
        entries = {"app.zen_browser.zen.desktop": sorted(want)}
        # No file role: the list leaves these with the file manager.
        want |= {"inode/directory": "org.example.Files.desktop", "application/zip": "org.example.Files.desktop"}
        for mime, app in want.items():
            entries.setdefault(app, []).append(mime)
        with tempfile.TemporaryDirectory(prefix="mios-default-apps-") as tmp:
            apps = Path(tmp, "share/applications")
            apps.mkdir(parents=True)
            Path(tmp, "share/mime").symlink_to("/usr/share/mime")
            for app, types in entries.items():
                (apps / app).write_text(f"[Desktop Entry]\nType=Application\nName={app}\nExec=/usr/bin/true %u\n"
                                        f"MimeType={';'.join(types)};\n")
            subprocess.run(["update-desktop-database", "-q", str(apps)], check=True)
            shutil.copy(LIST, apps)
            env = {"HOME": tmp, "PATH": os.defpath, "LANG": "C.UTF-8", "XDG_CURRENT_DESKTOP": "Hyprland",
                   "XDG_CONFIG_HOME": tmp + "/config", "XDG_DATA_HOME": tmp + "/data",
                   "XDG_CONFIG_DIRS": str(ROOT / "etc/xdg"), "XDG_DATA_DIRS": tmp + "/share"}
            got = {m: subprocess.run(["gio", "mime", m], env=env, capture_output=True, text=True)
                   .stdout.split("\n")[0].rsplit(": ", 1)[-1] for m in want}
        self.assertEqual(got, want)
        named = {line.split("=")[1] for line in LIST.read_text().splitlines() if "=" in line and line[0] != "#"}
        self.assertEqual(named, set(want.values()) - {"org.example.Files.desktop"})


class DesktopPackages(unittest.TestCase):
    """Programs mios.toml runs or lists, and the section that has to bring each one."""

    def declared(self, section, names):
        self.assertEqual(sorted(set(names) - set(SSOT["packages"][section]["pkgs"])), [], section)

    def test_track_keys_have_their_program(self):
        argv = SSOT["keybindings"]["global"]["action_argv"].values()
        self.assertIn("playerctl", {os.path.basename(a[0]) for a in argv})
        self.declared("hyprland", ["playerctl"])

    def test_every_launcher_section_has_an_installed_program(self):
        owners = {"htop": "htop", "mc": "mc", "ranger": "ranger", "ncdu": "ncdu", "lazygit": "lazygit",
                  "nmtui": "NetworkManager-tui"}
        self.assertLessEqual(set(owners), {row["argv"][0] for row in SSOT["terminal"]["tuis"]})
        # Each program is declared exactly once, in the graphical apps section or in utils. The terminal
        # tools are in utils (operator ruling 2026-12-19: the core image carries them), which
        # automation/05-repos.sh installs strictly: one of them missing from the repositories stops the build.
        sections = [SSOT["packages"][name]["pkgs"] for name in ("gnome-core-apps", "utils")]
        for package in owners.values():
            self.assertEqual(sum(package in pkgs for pkgs in sections), 1, package)

    def test_fonts_cover_emoji_and_east_asian_text(self):
        self.declared("gnome", ["google-noto-color-emoji-fonts", "google-noto-sans-cjk-vf-fonts"])

    def test_declared_features_are_installed_by_a_stage(self):
        stage = (ROOT / "automation/21-virt.sh").read_text()
        for section in ("steam", "docgen", "nut"):
            self.assertIn(f'\ninstall_packages "{section}"\n', stage)
        self.declared("steam", ["vkBasalt"])
        self.assertNotIn("wine-staging", SSOT["packages"]["steam"]["pkgs"])


if __name__ == "__main__":
    unittest.main()
