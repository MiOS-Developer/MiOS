#!/usr/bin/env python3
"""task_2146: [security.rpm] policy + rpm_gpg_gate in 06-enable-external-repos.sh."""
import os, re, subprocess, tempfile, tomllib, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SCRIPT = os.path.join(ROOT, "automation", "06-enable-external-repos.sh")
TOML = os.path.join(ROOT, "usr", "share", "mios", "mios.toml")


def gate(repos, toml=TOML, env=None):
    src = open(SCRIPT).read()
    m = re.search(r"^rpm_gpg_gate\(\) \{.*?^\}\n", src, re.S | re.M)
    if not m:
        return None
    with tempfile.TemporaryDirectory() as d:
        for name, body in repos.items():
            open(os.path.join(d, name), "w").write(body)
        prog = ("mios_warn(){ :; }\nREPO_DIR=%s\nBASH_SOURCE=(%s)\n%s\nrpm_gpg_gate %s\n"
                % (d, SCRIPT, m.group(0), d))
        e = dict(os.environ, MIOS_SSOT_TOML=toml, **(env or {}))
        return subprocess.run(["bash", "-c", prog], env=e, capture_output=True, text=True)


GOOD = "[tailscale]\ngpgcheck=1\nrepo_gpgcheck=1\n"
BAD = "[evil]\ngpgcheck=0\n"
BAD_META = "[evil2]\ngpgcheck=1\nrepo_gpgcheck=0\n"


class Policy(unittest.TestCase):
    def test_policy_table(self):
        p = tomllib.load(open(TOML, "rb"))["security"]["rpm"]
        self.assertIs(p["require_gpgcheck"], True)
        self.assertIn("enforce", p)
        self.assertIsInstance(p["gpgcheck_allow"], list)
        self.assertIsInstance(p["repo_gpgcheck_allow"], list)

    def test_gate_exists(self):
        self.assertIsNotNone(gate({}), "rpm_gpg_gate missing")

    def test_clean_passes(self):
        r = gate({"a.repo": GOOD})
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertNotIn("violation", r.stdout)

    def test_allowlisted_passes(self):
        r = gate({"a.repo": "[fedora-44]\ngpgcheck=1\nrepo_gpgcheck=0\n"})
        self.assertEqual(r.returncode, 0)
        self.assertNotIn("violation", r.stdout)
        r = gate({"a.repo": "[fedora-44]\ngpgcheck=0\n"})
        self.assertIn("violation", r.stdout)  # package check has no allowlist entry

    def test_policy_enforced_and_unlisted_fails(self):
        p = tomllib.load(open(TOML, "rb"))["security"]["rpm"]
        self.assertIs(p["enforce"], True)
        self.assertEqual(p["gpgcheck_allow"], [])
        r = gate({"a.repo": BAD})
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("evil", r.stdout)

    def test_unlisted_repo_gpgcheck0_flagged(self):
        self.assertIn("evil2", gate({"a.repo": BAD_META}).stdout)

    def test_enforce_fails(self):
        r = gate({"a.repo": BAD}, env={"MIOS_RPM_GPG_ENFORCE": "1"})
        self.assertNotEqual(r.returncode, 0)
        r = gate({"a.repo": GOOD}, env={"MIOS_RPM_GPG_ENFORCE": "1"})
        self.assertEqual(r.returncode, 0)

    def test_prefix_allow_is_not_substring(self):
        r = gate({"a.repo": "[xfedora-44]\ngpgcheck=0\n"})
        self.assertIn("xfedora-44", r.stdout)


class SwitchedOffCoprs(unittest.TestCase):
    def test_only_switched_off_copr_files_go(self):
        src = open(SCRIPT, encoding="utf-8").read()
        fn = re.search(r"^prune_disabled_coprs\(\) \{.*?^\}\n", src, re.S | re.M).group(0)
        with tempfile.TemporaryDirectory() as d:
            for name, text in (("_copr:off.repo", "[a]\nenabled=0\nrepo_gpgcheck=0\n"),
                               ("_copr:on.repo", "[b]\nenabled=1\nrepo_gpgcheck=0\n"),
                               ("_copr:unset.repo", "[c]\nrepo_gpgcheck=0\n"),
                               ("vendor.repo", "[d]\nenabled=0\nrepo_gpgcheck=0\n")):
                with open(os.path.join(d, name), "w", encoding="utf-8") as fh:
                    fh.write(text)
            subprocess.run(["bash", "-euc", "mios_log(){ :; }\n" + fn + 'prune_disabled_coprs "$1"', "_", d], check=True)
            self.assertEqual(sorted(os.listdir(d)), ["_copr:on.repo", "_copr:unset.repo", "vendor.repo"])


def read(*p):
    return open(os.path.join(ROOT, *p)).read()


class Sources(unittest.TestCase):
    def test_vendored_mirror_verifies_packages(self):
        m = read("src", "mios-rs", "miosd", "src", "main.rs")
        arm = m[m.index("let content = if vendored {"):m.index("} else {", m.index("let content = if vendored {"))]
        self.assertNotIn("gpgcheck=0\nskip", arm.replace("repo_gpgcheck=0", ""))
        self.assertEqual(arm.count("\ngpgcheck=1\ngpgkey=file:///usr/share/pki/rpm-gpg/"), 2)

    def test_local_mirror_verifies_packages(self):
        s = read("automation", "04-local-rpm-mirror.sh")
        self.assertNotRegex(s, r"(?m)^gpgcheck=0")
        self.assertIn("gpgcheck=1", s)

    def test_drift_check_and_fingerprint(self):
        d = read("automation", "98-drift-checks.sh")
        self.assertRegex(d, r"(?m)^check_rpm_gpgcheck\(\)")
        self.assertRegex(d, r"(?m)^    check_rpm_gpgcheck$")
        self.assertIn("rpm-gpg-fingerprint", read("automation", "05-repos.sh"))

    def test_lint_module_wired(self):
        self.assertIn("mod rpm_gpg;", read("tools", "native", "mios-ssot-lint", "src", "main.rs"))
        self.assertIn("gpgcheck", read("tools", "native", "mios-ssot-lint", "src", "rpm_gpg.rs"))


if __name__ == "__main__":
    unittest.main()
