#!/usr/bin/env python3
"""Task 3439: runtime pre-seed installs each runtime once before the apps, and rpm/flatpak Epiphany never coexist."""
import os, subprocess, tempfile, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BAKE = ROOT / "automation/61-flatpak-bake.sh"
TOML = ROOT / "usr/share/mios/mios.toml"

COMMON = '''mios_log() { echo "$*"; }
mios_ok() { echo "OK $*"; }
mios_warn() { echo "WARN $*"; }
mios_err() { echo "ERROR $*"; }
mios_skip() { echo "SKIP $*"; }
'''
FLATPAK = '''#!/usr/bin/env bash
echo "$*" >> "$MIOS_TEST_LOG"
case "$1" in
  remote-list) [[ "$*" == *name,url* ]] && printf 'fedora\\thttps://example.invalid/f\\nflathub\\thttps://example.invalid/h\\n' || printf 'fedora\\nflathub\\n';;
esac
exit 0
'''


def run_bake(preseed, apps="fedora:org.gnome.Epiphany,org.gnome.Loupe", script=BAKE):
    with tempfile.TemporaryDirectory(prefix="mios-t3439-") as t:
        t = Path(t)
        (t / "automation/lib").mkdir(parents=True)
        (t / "bin").mkdir()
        (t / "share/vendored").mkdir(parents=True)
        (t / "automation/lib/common.sh").write_text(COMMON)
        stage = t / "automation/61-flatpak-bake.sh"
        stage.write_text(script.read_text())
        for name, body in (("flatpak", FLATPAK), ("findmnt", "#!/bin/sh\necho rw\n")):
            (t / "bin" / name).write_text(body)
            (t / "bin" / name).chmod(0o755)
        log = t / "log"
        log.write_text("")
        env = dict(os.environ, PATH=f"{t/'bin'}:{os.environ['PATH']}", MIOS_TEST_LOG=str(log),
                   MIOS_DESKTOP_FLATPAKS=apps, MIOS_USR_DIR=str(t / "usr"),
                   MIOS_SHARE_DIR=str(t / "share"), MIOS_DESKTOP_RUNTIME_PRESEED=preseed)
        p = subprocess.run(["bash", str(stage), "--mios-flatpak-session"], env=env,
                           capture_output=True, text=True, timeout=60)
        return p.stdout + p.stderr, log.read_text().splitlines()


def installs(lines):
    return [l for l in lines if l.startswith("install ")]


class PreSeed(unittest.TestCase):
    def test_runtime_installed_once_before_apps(self):
        out, lines = run_bake("fedora:org.fedoraproject.Platform,fedora:org.fedoraproject.Platform")
        inst = installs(lines)
        rt = [i for i, l in enumerate(inst) if l.endswith("fedora org.fedoraproject.Platform")]
        self.assertEqual(len(rt), 2, inst)  # listed twice => flatpak handles repeat; order is what matters
        app = [i for i, l in enumerate(inst) if "org.gnome.Epiphany" in l]
        self.assertTrue(app and max(rt) < min(app), inst)
        self.assertIn("[runtime] Installing org.fedoraproject.Platform", out)
        self.assertIn("[application] Installing org.gnome.Epiphany", out)

    def test_no_preseed_means_no_runtime_phase(self):  # negative control: pre-seed removed
        out, lines = run_bake("")
        self.assertFalse([l for l in installs(lines) if "Platform" in l], lines)
        self.assertNotIn("[runtime]", out)


class Ssot(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.t = tomllib.loads(TOML.read_text())

    def test_ssot_preseeds_epiphany_runtime(self):
        d = self.t["desktop"]
        self.assertIn("fedora:org.fedoraproject.Platform", d.get("runtime_preseed", []))
        for ref in d["runtime_preseed"]:
            self.assertRegex(ref, r"^[a-z0-9-]+:[A-Za-z0-9_.-]+$")

    def test_single_browser_owner(self):
        o = self.t["desktop"]["exclusive_owners"]["epiphany"]
        self.assertEqual((o["owner"], o["rpm"]), ("flatpak", "epiphany-runtime"))
        self.assertIn("fedora:org.gnome.Epiphany", self.t["desktop"]["flatpaks"])
        for name, sec in self.t.get("packages", {}).items():
            pkgs = sec.get("pkgs", []) if isinstance(sec, dict) else []
            self.assertNotIn(o["rpm"], pkgs, f"[packages.{name}] co-installs the rpm owner")


if __name__ == "__main__":
    unittest.main()
