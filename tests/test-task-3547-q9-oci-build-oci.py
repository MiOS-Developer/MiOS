#!/usr/bin/env python3
"""task_3547: bake-smoke takes a profile (full, dev, cloud) and names a missing component."""
import os, stat, subprocess, tempfile, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SMOKE = ROOT / "tests" / "bake-smoke.sh"
SHIM = """#!/bin/sh
# logging podman stub: no real image; FAKE_MISSING names a command/path the "image" lacks
echo "podman $*" >> "$STUB_LOG"
case "$1" in image) exit 0;; esac
last=""; for a in "$@"; do last="$a"; done
case "$last" in *SMOKE_RUN_PASS*) echo SMOKE_RUN_PASS; exit 0;; esac
[ -n "$FAKE_MISSING" ] && case "$last" in *"$FAKE_MISSING"*) exit 1;; esac
exit 0
"""


class BakeSmokeProfile(unittest.TestCase):
    def run_smoke(self, *args, missing=""):
        with tempfile.TemporaryDirectory() as d:
            bindir = Path(d) / "bin"; bindir.mkdir()
            for n, body in (("podman", SHIM), ("sudo", '#!/bin/sh\nexec "$@"\n')):
                (bindir / n).write_text(body); (bindir / n).chmod(0o755)
            env = dict(os.environ, PATH=f"{bindir}:{os.environ['PATH']}",
                       STUB_LOG=str(Path(d) / "log"), FAKE_MISSING=missing)
            r = subprocess.run(["bash", str(SMOKE), "img", *args], env=env,
                               capture_output=True, text=True)
            return r, r.stdout + r.stderr

    def test_ssot_declares_the_three_profiles(self):
        t = tomllib.load(open(ROOT / "usr/share/mios/mios.toml", "rb"))
        self.assertIn("dev", t["profiles"])
        self.assertEqual(t["profiles"]["dev"]["extends"], ["core"])
        self.assertIn("just", t["testing"]["smoke_components"]["profiles"]["dev"]["commands"])

    def test_each_profile_passes(self):
        for p, name in (("full", "full"), ("dev", "dev"), ("cloud", "core")):
            r, out = self.run_smoke(p)
            self.assertEqual(r.returncode, 0, out)
            self.assertIn(f"profile {name} components present", out)

    def test_dev_missing_component_fails_naming_it(self):
        r, out = self.run_smoke("dev", missing="command -v gh")
        self.assertEqual(r.returncode, 1, out)
        self.assertRegex(out, r"MISSING \(profile dev\) commands: gh")

    def test_undeclared_profile_is_refused(self):
        r, out = self.run_smoke("zz-planted")
        self.assertEqual(r.returncode, 2, out)
        self.assertIn("zz-planted", out)


if __name__ == "__main__":
    unittest.main()
