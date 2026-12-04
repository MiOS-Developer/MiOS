#!/usr/bin/env python3
# AI-hint: Every app a file role names in mios.toml is in [desktop].flatpaks, and a Hyprland session opens each common file type with it and leaves folders and archives alone.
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

    @unittest.skipUnless(shutil.which("gio"), "gio is not installed")
    def test_hyprland_opens_files_with_the_role_app(self):
        want = {mime: f"{flatpak(SSOT['mios-find']['aliases'][role])}.desktop"
                for role, types in ROLES.items() for mime in types}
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


if __name__ == "__main__":
    unittest.main()
