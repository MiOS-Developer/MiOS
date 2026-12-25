#!/usr/bin/env python3
"""Task 1704: Law 14 policy is Rust-only in SSOT; the check has no hardcoded exemption
(miosd drift/governance.rs holds the cases that run it)."""
import os, re, unittest
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CHECK = os.path.join(ROOT, "automation/98-drift-checks.sh")
TOML = os.path.join(ROOT, "usr/share/mios/mios.toml")

def func_body():
    s = open(CHECK).read()
    m = re.search(r"^check_target_languages\(\) \{.*?^\}\n", s, re.S | re.M)
    return m.group(0)

class T(unittest.TestCase):
    def test_policy_in_ssot(self):
        self.assertRegex(open(TOML).read(), r'(?m)^policy\s*=\s*"rust-only"')
    def test_no_hardcoded_exemption(self):
        self.assertNotIn("mios-portal-app", func_body())
if __name__ == "__main__":
    unittest.main()
