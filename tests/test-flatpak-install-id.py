#!/usr/bin/env python3
# AI-hint: Checks that installing an app by its name or a guessed ID installs the real app, and that unclear names install nothing.
# AI-related: /usr/libexec/mios/mios-flatpak
import json, os, pathlib, subprocess, tempfile, unittest

TOOL = pathlib.Path(__file__).resolve().parents[1] / "usr/libexec/mios/mios-flatpak"
FAKE = r'''#!/bin/bash
echo "$*" >> "$LOG"
case "$1" in
  remote-info) [ "$3" = com.spotify.Client ] ;;
  search) last="${!#}"; case "${last,,}" in
      *spotify*) printf 'com.spotify.Client\tSpotify\ncom.example.Skin\tSpotify Skin\n' ;;
      *notes*) printf 'a.b.One\tNotes\na.b.Two\tNotes\n' ;;
    esac ;;
  install) echo "Installing ${!#}" ;;
esac
'''


class InstallId(unittest.TestCase):
    def install(self, name):
        with tempfile.TemporaryDirectory() as root:
            fake = pathlib.Path(root, "flatpak")
            fake.write_text(FAKE)
            fake.chmod(0o755)
            env = dict(os.environ, PATH=f"{root}:{os.environ['PATH']}", LOG=f"{root}/log", TMPDIR=root)
            out = subprocess.run([TOOL, "install", name, "--user"], env=env, text=True, capture_output=True, timeout=30)
            installs = [l for l in pathlib.Path(root, "log").read_text().splitlines() if l.startswith("install")]
            return json.loads(out.stdout), installs

    def test_real_id_name_and_guessed_id_install_the_same_app(self):
        for name in ("com.spotify.Client", "Spotify", "org.spotify.flatpak"):
            with self.subTest(name):
                answer, installs = self.install(name)
                self.assertEqual((True, "com.spotify.Client"), (answer["ok"], answer["id"]))
                self.assertTrue(len(installs) == 1 and installs[0].endswith(" com.spotify.Client"), installs)

    def test_unclear_or_unknown_names_install_nothing(self):
        for name, offered in (("notes", 2), ("org.nothing.Here", 0)):
            with self.subTest(name):
                answer, installs = self.install(name)
                self.assertEqual((False, offered, []), (answer["ok"], len(answer["did_you_mean"]), installs))


if __name__ == "__main__":
    unittest.main()
