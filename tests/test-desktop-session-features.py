#!/usr/bin/env python3
# AI-hint: What a person at a MiOS desktop has to find working: the system dconf defaults (font, cursor, window buttons)
#          reach GTK apps, the default cursor theme is the MiOS one. Each case runs the real install stage or program in a
#          private mount namespace (bubblewrap) and reads the result the way an application does.
# AI-related: automation/10-locale-theme.sh, automation/57-gnome.sh, etc/dconf/db/local.d/00-mios-theme, usr/share/mios/mios.toml
# AI-functions: Sandbox, SystemThemeDefaults
import os
import pathlib
import re
import shutil
import subprocess
import tempfile
import tomllib
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
SSOT = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))


class Sandbox(unittest.TestCase):
    """A private copy of the few writable trees a stage touches; everything else of the host is read-only."""

    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="mios-desktop-")
        self.addCleanup(self.temporary.cleanup)
        self.base = pathlib.Path(self.temporary.name)
        self.bin = self.base / "bin"
        self.bin.mkdir()

    def stub(self, *names: str) -> None:
        for name in names:
            path = self.bin / name
            path.write_text("#!/bin/sh\nexit 0\n")
            path.chmod(0o755)

    def run_in(self, argv: list[str], binds: dict[str, pathlib.Path], env: dict[str, str] | None = None):
        command = ["bwrap", "--unshare-user", "--uid", "0", "--gid", "0", "--ro-bind", "/", "/", "--dev", "/dev",
                   "--proc", "/proc", "--tmpfs", "/tmp", "--ro-bind", str(ROOT), "/tmp/tree",
                   "--ro-bind", str(self.bin), "/tmp/bin"]
        for target, source in binds.items():
            command += ["--bind", str(source), target]
        settings = {"PATH": "/tmp/bin:/usr/bin:/usr/sbin", "HOME": "/tmp", "XDG_RUNTIME_DIR": "/tmp", **(env or {})}
        for key, value in settings.items():
            command += ["--setenv", key, value]
        return subprocess.run(command + argv, capture_output=True, text=True, timeout=60)


@unittest.skipUnless(shutil.which("bwrap"), "bubblewrap is not installed")
class SystemThemeDefaults(Sandbox):
    @unittest.skipUnless(shutil.which("dconf") and os.path.isdir("/usr/share/dconf"), "dconf is not installed")
    def test_gtk_apps_read_the_system_defaults_after_the_theme_stage(self):
        etc, share = self.base / "etc-dconf", self.base / "share-dconf"
        shutil.copytree(ROOT / "etc/dconf", etc)
        (etc / "profile").mkdir(exist_ok=True)
        (etc / "profile/user").write_text("user-db:user\nsystem-db:local\n")
        share.mkdir()
        self.stub("flatpak", "glib-compile-schemas")
        binds = {"/etc/dconf": etc, "/usr/share/dconf": share}
        stage = self.run_in(["bash", "/tmp/tree/automation/10-locale-theme.sh"], binds)
        self.assertEqual(stage.returncode, 0, stage.stdout + stage.stderr)
        font = f"{SSOT['theme']['font']['family']} {SSOT['theme']['font']['size']}"
        wanted = {
            "/org/gnome/desktop/interface/font-name": font,
            "/org/gnome/desktop/interface/monospace-font-name": font,
            "/org/gnome/desktop/interface/gtk-theme": SSOT["appearance"]["gtk_theme"],
            "/org/gnome/desktop/interface/icon-theme": SSOT["appearance"]["icon_theme"],
            "/org/gnome/desktop/interface/cursor-theme": SSOT["theme"]["cursor_linux"]["theme"],
            "/org/gnome/desktop/wm/preferences/button-layout": SSOT["appearance"]["client_decoration_layout"],
        }
        for key, value in wanted.items():
            with self.subTest(key=key):
                read = self.run_in(["dconf", "read", key], binds, {"XDG_CONFIG_HOME": "/tmp/none"})
                self.assertEqual(read.stdout.strip(), f"'{value}'", read.stderr)

    def test_default_cursor_theme_is_the_mios_one(self):
        text = (ROOT / "automation/57-gnome.sh").read_text(encoding="utf-8")
        block = re.search(r'mios_ok "Bibata cursor installed[^\n]*\n(.*?)mkdir -p /usr/share/cursors', text, re.S)
        self.assertIsNotNone(block, "57-gnome.sh: no step after the cursor theme is installed")
        theme = SSOT["theme"]["cursor_linux"]["theme"]
        icons, alternatives = self.base / "icons", self.base / "alternatives"
        (icons / theme / "cursors").mkdir(parents=True)
        (icons / theme / "cursor.theme").write_text(f"[Icon Theme]\nName={theme}\n")
        (icons / "default").mkdir()
        (icons / "default/index.theme").write_text("[Icon Theme]\nInherits=Adwaita\n")  # as libXcursor ships it
        alternatives.mkdir()
        (self.bin / "step.sh").write_text("set -euo pipefail\nmios_ok() { :; }\n"
                                          f"BIBATA_DIR=/usr/share/icons/{theme}\n" + block.group(1))
        result = self.run_in(["bash", "/tmp/bin/step.sh"],
                             {"/usr/share/icons": icons, "/etc/alternatives": alternatives,
                              "/var/lib/alternatives": alternatives})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(f"Inherits={theme}\n", (icons / "default/index.theme").read_text())


if __name__ == "__main__":
    unittest.main()
