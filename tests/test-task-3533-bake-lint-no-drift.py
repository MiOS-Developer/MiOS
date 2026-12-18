#!/usr/bin/env python3
"""task_3533: the bake runs no drift gate and ends in a fatal-warnings lint with [build.lint] skips."""
import os, re, subprocess, tempfile, shutil, unittest, tomllib

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def code_lines(text):
    return [l for l in text.splitlines() if not l.lstrip().startswith("#")]


class T(unittest.TestCase):
    def cf(self):
        return open(os.path.join(ROOT, "Containerfile")).read()

    def test_no_drift_check_in_bake(self):
        self.assertNotRegex("\n".join(code_lines(self.cf())), r"drift-check")

    def test_fatal_warnings_lint(self):
        self.assertIn("bootc container lint --fatal-warnings", "\n".join(code_lines(self.cf())))

    def test_lint_skip_list_in_ssot(self):
        t = tomllib.load(open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb"))
        self.assertIsInstance(t["build"]["lint"]["skip"], list)

    def test_runner_image(self):
        y = open(os.path.join(ROOT, ".github/workflows/mios-ci.yml")).read()
        self.assertNotIn("ubuntu-24.04", y)
        self.assertIn("runs-on: ubuntu-26.04", y)

    def _gate(self, containerfile):
        d = tempfile.mkdtemp()
        try:
            open(os.path.join(d, "Containerfile"), "w").write(containerfile)
            script = os.path.join(ROOT, "automation/98-drift-checks.sh")
            src = open(script).read()
            self.assertIn("check_bake_containerfile", src)
            r = subprocess.run(["bash", "-c",
                f'MIOS_DRIFT_CHECK_ROOT={d} source <(sed -n "/^_violation()/,/^}}/p;/^check_bake_containerfile()/,/^}}/p" {script}); '
                f'ROOT={d}; V=0; _violation(){{ echo "VIOLATION $*"; }}; check_bake_containerfile'],
                capture_output=True, text=True, executable="/bin/bash")
            return r.stdout + r.stderr
        finally:
            shutil.rmtree(d)

    def test_gate_leg_negative_and_positive(self):
        good = "RUN bootc container lint --fatal-warnings\n"
        self.assertNotIn("VIOLATION", self._gate(good))
        self.assertRegex(self._gate(good + "RUN miosd drift-check\n"), r"VIOLATION.*drift-check")
        self.assertRegex(self._gate("RUN bootc container lint\n"), r"VIOLATION.*fatal-warnings")
        self.assertNotIn("VIOLATION", self._gate("# miosd drift-check\n" + good))


if __name__ == "__main__":
    unittest.main()
