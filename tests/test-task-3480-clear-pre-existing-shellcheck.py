#!/usr/bin/env python3
"""Task 3480: the audited shell scripts are shellcheck-clean and carry no audited dead code."""
import re
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
VERBS = ["mios-apps", "mios-coderun-session", "mios-env-probe", "mios-flatpak-init",
         "mios-flatpak-install", "mios-gui", "mios-screenshot", "mios-steamcmd",
         "mios-tool-clone", "mios-window"]
FILES = ["usr/libexec/mios/capability-audit.sh", "usr/libexec/mios/system-summary.sh",
         "usr/lib/mios/log.sh"] + [f"usr/libexec/mios/{v}" for v in VERBS]


def redundant_set(text):
    """True when the first set line after `set -euo pipefail` (blank and umask lines skipped) is set -u / set -eu."""
    m = re.search(r"^set -euo pipefail\n((?:\s*\n|umask [^\n]*\n)*)(set -(?:eu|u))$", text, re.M)
    return m is not None


def shellcheck(paths):
    r = subprocess.run(["shellcheck", "-f", "gcc", *map(str, paths)], capture_output=True, text=True)
    return [l for l in r.stdout.splitlines() if l.strip()]


@unittest.skipUnless(shutil.which("shellcheck"), "shellcheck not installed")
class ShellcheckClean(unittest.TestCase):
    def test_thirteen_files_have_zero_findings(self):
        self.assertEqual(shellcheck([ROOT / f for f in FILES]), [])

    def test_planted_unused_variable_is_caught(self):
        with tempfile.TemporaryDirectory() as d:
            p = Path(d) / "mios-gui"
            p.write_text((ROOT / "usr/libexec/mios/mios-gui").read_text() + "\nx=$(true)\n")
            self.assertTrue(any("SC2034" in l for l in shellcheck([p])))


class DeadCode(unittest.TestCase):
    def test_no_redundant_set_in_ten_verbs(self):
        for v in VERBS:
            self.assertFalse(redundant_set((ROOT / "usr/libexec/mios" / v).read_text()), v)

    def test_redundant_set_detector_names_planted_file(self):
        text = (ROOT / "usr/libexec/mios/mios-apps").read_text()
        planted = text.replace("set -euo pipefail\n", "set -euo pipefail\n\nset -u\n", 1)
        self.assertTrue(redundant_set(planted))

    def test_dead_functions_removed(self):
        def has(f, name):
            return re.search(rf"^\s*{name}\s*\(\)", (ROOT / f).read_text(), re.M) is not None
        self.assertFalse(has("usr/libexec/mios/capability-audit.sh", "check_pass"))
        self.assertFalse(has("usr/libexec/mios/system-summary.sh", "check_status"))
        self.assertFalse(has("usr/lib/mios/log.sh", "mios_check_err"))
        self.assertFalse(has("usr/lib/mios/log.sh", "mios_check_skip"))
        self.assertTrue(has("usr/lib/mios/log.sh", "mios_check_ok"))

    def test_log_selftest_still_passes(self):
        r = subprocess.run(["bash", str(ROOT / "usr/lib/mios/log.sh"), "--selftest"],
                           capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stderr)


if __name__ == "__main__":
    unittest.main()
