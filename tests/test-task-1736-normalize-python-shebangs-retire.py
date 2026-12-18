#!/usr/bin/env python3
"""Task 1736: libexec Python tools use the sanctioned shebang; the drift check enforces it."""
import os
import subprocess
import tempfile
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
GATE = os.path.join(ROOT, "automation", "98-drift-checks.sh")
CHECK = "check_libexec_python_shebangs"
SANCTIONED = "#!/usr/bin/env python3"


def first_line(rel):
    with open(os.path.join(ROOT, rel), "rb") as f:
        return f.readline().decode().rstrip("\r\n")


def run_check(root):
    env = dict(os.environ, MIOS_DRIFT_CHECK_ROOT=root)
    return subprocess.run(["bash", GATE, CHECK], env=env, capture_output=True, text=True)


class ShebangTests(unittest.TestCase):
    def test_two_tools_use_sanctioned_shebang(self):
        for t in ("mios-cdp-fetch", "mios-smart-resize"):
            self.assertEqual(first_line("usr/libexec/mios/" + t), SANCTIONED)

    def test_no_venv_interpreter_in_the_two_shebangs(self):
        for t in ("mios-cdp-fetch", "mios-smart-resize"):
            self.assertNotIn(".venv", first_line("usr/libexec/mios/" + t))

    def _scratch(self, shebang):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        d = os.path.join(tmp.name, "usr", "libexec", "mios")
        os.makedirs(d)
        with open(os.path.join(d, "mios-sample"), "w") as f:
            f.write(shebang + "\nprint(1)\n")
        return tmp.name

    def test_check_passes_on_sanctioned(self):
        r = run_check(self._scratch(SANCTIONED))
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_check_fails_on_venv_shebang(self):
        r = run_check(self._scratch("#!/usr/lib/mios/agents/.venv/bin/python3"))
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("mios-sample", r.stderr)

    def test_check_fails_on_env_with_path(self):
        r = run_check(self._scratch("#!/usr/bin/env /usr/lib/mios/agents/.venv/bin/python3"))
        self.assertNotEqual(r.returncode, 0)

    def test_check_passes_on_this_tree(self):
        r = run_check(ROOT)
        self.assertEqual(r.returncode, 0, r.stderr)


if __name__ == "__main__":
    unittest.main()
