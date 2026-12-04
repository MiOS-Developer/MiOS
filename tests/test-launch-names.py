#!/usr/bin/env python3
# AI-hint: Checks that an app gets the name people use (Spotify, not "client") and that mios-launch works through its link in /usr/local/bin.
# AI-related: /usr/libexec/mios/mios-apps, /usr/libexec/mios/mios-launch
import os, pathlib, subprocess, tempfile, unittest

TOOLS = pathlib.Path(__file__).resolve().parents[1] / "usr/libexec/mios"


class LaunchNames(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.bin = pathlib.Path(self.tmp.name)

    def tool(self, name, text):
        (self.bin / name).write_text(text)
        (self.bin / name).chmod(0o755)

    def test_flatpak_names(self):
        self.tool("flatpak", "#!/bin/sh\nprintf 'com.spotify.Client\\tSpotify\\norg.gnome.Calendar\\tCalendar\\n'\n")
        env = dict(os.environ, PATH=f"{self.bin}:{os.environ['PATH']}")
        out = subprocess.run([TOOLS / "mios-apps", "--category", "linux-flatpak"], env=env, text=True, capture_output=True, timeout=60).stdout
        names = {line.split()[0]: line for line in out.splitlines() if "(" in line}
        self.assertEqual({"spotify", "calendar"}, set(names))

    def test_helper_is_found_through_a_link(self):
        line = next(l for l in (TOOLS / "mios-launch").read_text().splitlines() if "mios-desktop-launch\"" in l and "python3 -" in l)
        expression = line.split('"$_desktop_resolution" ')[1].split(' "$@"')[0]
        self.tool("real", f"#!/bin/bash\nprintf %s {expression}\n")
        (self.bin / "links").mkdir()
        (self.bin / "links/mios-launch").symlink_to(self.bin / "real")
        out = subprocess.run([self.bin / "links/mios-launch"], text=True, capture_output=True, timeout=20).stdout
        self.assertEqual(f"{self.bin}/mios-desktop-launch", out)


if __name__ == "__main__":
    unittest.main()
