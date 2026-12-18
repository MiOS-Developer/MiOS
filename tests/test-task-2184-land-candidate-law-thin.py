#!/usr/bin/env python3
"""Law 18 THIN-GLUE-BUDGET: check_bash_thin_glue_budget bites, roster is shrink-only."""
import os, re, shutil, subprocess, tempfile, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
GATE = os.path.join(ROOT, "automation", "98-drift-checks.sh")
REAL_TOML = os.path.join(ROOT, "usr", "share", "mios", "mios.toml")


def toml(roster):
    items = "".join(f'  "{f}",\n' for f in roster)
    return ('[laws.thin_glue]\nmax_lines = 200\nmax_functions = 8\n'
            f'roots = ["automation", "usr/libexec/mios"]\ngrandfathered = [\n{items}]\n')


def big(lines=250):
    return "#!/usr/bin/env bash\n" + "echo x\n" * lines


def funcs(n):
    return "#!/usr/bin/env bash\n" + "".join(f"f{i}() {{ :; }}\n" for i in range(n))


class Gate(unittest.TestCase):
    def run_gate(self, files, roster=()):
        d = tempfile.mkdtemp(prefix="mios-thin-glue-")
        self.addCleanup(shutil.rmtree, d, True)
        for rel, body in {**files, "usr/share/mios/mios.toml": toml(roster)}.items():
            p = os.path.join(d, rel)
            os.makedirs(os.path.dirname(p), exist_ok=True)
            open(p, "w").write(body)
        subprocess.run(["git", "init", "-q", d], check=True)
        subprocess.run(["git", "-C", d, "add", "-A"], check=True)  # scratch repo only
        r = subprocess.run(["bash", GATE, "check_bash_thin_glue_budget"], capture_output=True,
                           text=True, env={**os.environ, "MIOS_DRIFT_CHECK_ROOT": d})
        return r.returncode, r.stdout + r.stderr

    def test_small_script_passes(self):
        rc, out = self.run_gate({"automation/a.sh": big(50)})
        self.assertEqual(rc, 0, out)

    def test_oversized_lines_fail(self):
        rc, out = self.run_gate({"usr/libexec/mios/new-tool": big()})
        self.assertNotEqual(rc, 0, out)
        self.assertIn("usr/libexec/mios/new-tool", out)

    def test_too_many_functions_fail(self):
        rc, out = self.run_gate({"automation/f.sh": funcs(9)})
        self.assertNotEqual(rc, 0, out)

    def test_eight_functions_ok(self):
        rc, out = self.run_gate({"automation/f.sh": funcs(8)})
        self.assertEqual(rc, 0, out)

    def test_roster_allows_oversized(self):
        rc, out = self.run_gate({"automation/old.sh": big()}, ["automation/old.sh"])
        self.assertEqual(rc, 0, out)

    def test_stale_roster_entry_fails_shrink_only(self):
        rc, out = self.run_gate({"automation/old.sh": big(10)}, ["automation/old.sh", "automation/gone.sh"])
        self.assertNotEqual(rc, 0, out)
        self.assertIn("automation/old.sh", out)
        self.assertIn("automation/gone.sh", out)

    def test_non_bash_ignored(self):
        rc, out = self.run_gate({"automation/x.py": "#!/usr/bin/env python3\n" + "x=1\n" * 400})
        self.assertEqual(rc, 0, out)


class Ssot(unittest.TestCase):
    def test_law18_registered_with_roster(self):
        t = open(REAL_TOML).read()
        self.assertRegex(t, r'id = 18,\s+slug = "THIN-GLUE-BUDGET".*check_bash_thin_glue_budget')
        self.assertIn("[laws.thin_glue]", t)
        self.assertTrue(re.search(r'grandfathered = \[\s*"', t.split("[laws.thin_glue]")[1]))

    def test_gate_defined_and_registered(self):
        s = open(GATE).read()
        self.assertIn("check_bash_thin_glue_budget() {", s)
        self.assertRegex(s, r"\n    check_bash_thin_glue_budget\n")

    def test_real_tree_green(self):
        r = subprocess.run(["bash", GATE, "check_bash_thin_glue_budget"], capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)


if __name__ == "__main__":
    unittest.main()
