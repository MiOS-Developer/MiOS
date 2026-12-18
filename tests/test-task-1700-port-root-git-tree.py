#!/usr/bin/env python3
"""task_1700: root-as-git-tree machinery ported to `miosd root {verify,git-init,sync}`."""
import re, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SYS = ROOT / "usr/lib/systemd/system"
LIBEXEC = ROOT / "usr/libexec/mios"
MIOSD = ROOT / "src/mios-rs/miosd/src"


def rs_sources():
    return "\n".join(p.read_text() for p in MIOSD.rglob("*.rs"))


def exec_lines(unit):
    return re.findall(r"^ExecStart=(.*)$", (SYS / unit).read_text(), re.M)


class _T(unittest.TestCase):
    def rx(self, pat, text, msg=""):
        self.assertTrue(re.search(pat, text), "missing /%s/ %s" % (pat, msg))

    def nrx(self, pat, text):
        self.assertFalse(re.search(pat, text), "unexpected /%s/" % pat)


class UnitsInvokeMiosd(_T):
    def test_verify_unit_runs_miosd_root_verify(self):
        self.assertEqual(exec_lines("mios-verify-root.service"), ["/usr/bin/miosd root verify"])

    def test_git_init_unit_runs_miosd_root_git_init(self):
        self.assertEqual(exec_lines("mios-git-root-init.service"), ["/usr/bin/miosd root git-init"])
        self.assertIn("ConditionPathExists=/usr/bin/miosd", (SYS / "mios-git-root-init.service").read_text())

    def test_verify_unit_stays_ostree_gated(self):  # negative: gate must not be dropped
        self.assertIn("ConditionPathExists=/run/ostree-booted", (SYS / "mios-verify-root.service").read_text())

    def test_units_do_not_call_bash_directly(self):
        for u in ("mios-verify-root.service", "mios-git-root-init.service"):
            for line in exec_lines(u):
                self.assertNotIn(".sh", line, u)


class MutabilityGatePreserved(_T):
    def test_bash_fallback_gate_present(self):
        s = (LIBEXEC / "mios-sync-to-root").read_text()
        self.rx(r'-e /run/ostree-booted \] && \[ ! -w "\$DEST_ABS/usr" \]', s)
        self.assertIn("Immutable bootc/ostree root", s)

    def test_rust_sync_refuses_immutable(self):
        s = rs_sources()
        self.rx(r"/run/ostree-booted", s)
        self.rx(r"(?i)immutable bootc/ostree root", s)


class RustPortExists(_T):
    def test_root_subcommands_registered(self):
        s = rs_sources()
        for sub in ("Verify", "GitInit", "Sync"):
            self.rx(r"\b%s\b" % sub, s)
        self.rx(r'name = "git-init"', s)
        self.rx(r"enum\s+Root(Cmd|Command|Action)", s)

    def test_verify_fails_closed_on_mismatch(self):
        s = rs_sources()
        self.rx(r"fn\s+root_verify|fn\s+verify_root", s)
        self.nrx(r"may be normal on transient deploy", s)


class RustRegistration(_T):
    def test_main_only_registers_and_dispatches(self):
        m = (MIOSD / "main.rs").read_text()
        self.assertIn("mod root_tree;", m)
        self.rx(r"root_tree::run\(", m)
        self.assertTrue((MIOSD / "root_tree.rs").is_file())

    def test_gate_is_a_pure_function_with_unit_tests(self):
        s = (MIOSD / "root_tree.rs").read_text()
        self.rx(r"pub fn sync_gate\(ostree_marker: bool, usr_writable: bool\)", s)
        self.rx(r"fn gate_refuses_immutable", s)
        self.nrx(r"tolerating|may be normal", s)


if __name__ == "__main__":
    unittest.main()
