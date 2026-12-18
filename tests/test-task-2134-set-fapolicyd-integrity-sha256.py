#!/usr/bin/env python3
"""task 2134: fapolicyd integrity=sha256 on both conf copies, SSOT-driven, trust DB regenerated after."""
import os, re, shutil, subprocess, tempfile, unittest
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
def rd(p): return open(os.path.join(ROOT, p)).read()

class T(unittest.TestCase):
    def test_vendor_conf(self):
        self.assertRegex(rd("usr/lib/fapolicyd/fapolicyd.conf"), r"(?m)^integrity = sha256$")
        self.assertNotRegex(rd("usr/lib/fapolicyd/fapolicyd.conf"), r"(?m)^integrity = none")
    def test_ssot_key(self):
        sec = rd("usr/share/mios/mios.toml").split("[security.fapolicyd_trust]")[1].split("\n[")[0]
        self.assertRegex(sec, r'(?m)^integrity = "sha256"')
    def test_script_order_and_degrade_open(self):
        s = rd("automation/51-hardening.sh")
        self.assertIn("/usr/lib/fapolicyd/fapolicyd.conf", s)
        self.assertIn("/etc/fapolicyd/fapolicyd.conf", s)
        self.assertLess(s.index("integrity"), s.index("fapolicyd-cli --update"))
        self.assertIn("|| true", s)
    def test_loop_behaviour(self):
        s = rd("automation/51-hardening.sh")
        m = re.search(r"(_integ=.*?\ndone\n)", s, re.S)
        self.assertTrue(m)
        for start, want in (("integrity = none\n", 1), ("permissive = 0\n", 1)):
            d = tempfile.mkdtemp()
            try:
                cs = []
                for sub in ("usr/lib", "etc"):
                    os.makedirs(f"{d}/{sub}/fapolicyd"); c = f"{d}/{sub}/fapolicyd/fapolicyd.conf"
                    open(c, "w").write(start); cs.append(c)
                body = m.group(1).replace("/usr/lib/fapolicyd", d + "/usr/lib/fapolicyd").replace(" /etc/fapolicyd", " " + d + "/etc/fapolicyd")
                r = subprocess.run(["bash", "-c", f'_h51="{ROOT}"\n' + body], capture_output=True, text=True)
                self.assertEqual(r.returncode, 0, r.stderr)
                for c in cs:
                    t = open(c).read()
                    self.assertEqual(len(re.findall(r"(?m)^integrity = sha256$", t)), want)
                    self.assertNotIn("integrity = none", t)
            finally: shutil.rmtree(d)
    def test_missing_conf_degrades_open(self):
        s = rd("automation/51-hardening.sh"); m = re.search(r"(_integ=.*?\ndone\n)", s, re.S)
        r = subprocess.run(["bash", "-c", f'set -e\n_h51="{ROOT}"\n' + m.group(1)], capture_output=True)
        self.assertEqual(r.returncode, 0)
    def _drift(self, conf):
        s = rd("automation/98-drift-checks.sh")
        m = re.search(r"(check_fapolicyd_integrity\(\) \{.*?\n\}\n)", s, re.S)
        self.assertTrue(m)
        self.assertIn("\n    check_fapolicyd_integrity\n", s)
        d = tempfile.mkdtemp()
        try:
            os.makedirs(d + "/usr/lib/fapolicyd"); open(d + "/usr/lib/fapolicyd/fapolicyd.conf", "w").write(conf)
            script = f'ROOT="{d}"\nV=0\n_violation(){{ V=1; }}\n' + m.group(1) + "\ncheck_fapolicyd_integrity >/dev/null\nexit $V\n"
            return subprocess.run(["bash", "-c", script], capture_output=True).returncode
        finally: shutil.rmtree(d)
    def test_drift_check(self):
        self.assertEqual(self._drift("integrity = sha256\n"), 0)
        self.assertEqual(self._drift("integrity = none\n"), 1)
        self.assertEqual(self._drift("permissive = 0\n"), 1)

if __name__ == "__main__": unittest.main()
