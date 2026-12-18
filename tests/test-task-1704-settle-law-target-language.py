#!/usr/bin/env python3
"""Task 1704: Law 14 policy is Rust-only in SSOT; the check has no hardcoded exemption
and admits a non-Rust language only through a [laws.target_languages.domains.*] entry."""
import os, re, shutil, subprocess, tempfile, unittest
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CHECK = os.path.join(ROOT, "automation/98-drift-checks.sh")
TOML = os.path.join(ROOT, "usr/share/mios/mios.toml")

def func_body():
    s = open(CHECK).read()
    m = re.search(r"^check_target_languages\(\) \{.*?^\}\n", s, re.S | re.M)
    return m.group(0)

def run_check(files, extra_toml=""):
    d = tempfile.mkdtemp()
    try:
        os.makedirs(d + "/usr/share/mios")
        t = open(TOML).read() + extra_toml
        open(d + "/usr/share/mios/mios.toml", "w").write(t)
        subprocess.run(["git", "init", "-q", d], check=True)
        for f in files:
            os.makedirs(os.path.dirname(os.path.join(d, f)), exist_ok=True)
            open(os.path.join(d, f), "w").write("x")
        h = 'ROOT=%s\nV=0\n_violation(){ echo "VIOLATION $*"; V=1; }\n%s\ncheck_target_languages\nexit $V\n' % (d, func_body())
        p = subprocess.run(["bash", "-c", h], capture_output=True, text=True)
        return p.returncode, p.stdout + p.stderr
    finally:
        shutil.rmtree(d)

class T(unittest.TestCase):
    def test_policy_in_ssot(self):
        self.assertRegex(open(TOML).read(), r'(?m)^policy\s*=\s*"rust-only"')
    def test_no_hardcoded_exemption(self):
        self.assertNotIn("mios-portal-app", func_body())
    def test_go_in_portal_app_rejected(self):
        rc, out = run_check(["tools/mios-portal-app/main.go"])
        self.assertEqual(rc, 1, out)
    def test_go_unknown_path_rejected(self):
        self.assertEqual(run_check(["src/x/main.go"])[0], 1)
    def test_declared_domain_admits_go(self):
        dom = '\n[laws.target_languages.domains.x]\nlanguage="Go"\nextensions=[".go"]\nglobs=["src/x/*"]\nreason="lib demands"\n'
        self.assertEqual(run_check(["src/x/main.go"], dom)[0], 0)
        self.assertEqual(run_check(["src/y/main.go"], dom)[0], 1)
if __name__ == "__main__":
    unittest.main()
