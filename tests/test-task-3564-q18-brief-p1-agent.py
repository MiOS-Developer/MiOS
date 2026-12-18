#!/usr/bin/env python3
"""task_3564 (Q18): coderun runtime is krun with /dev/kvm, else hardened crun; no simulated microVM."""
import os
import re
import subprocess
import tempfile
import unittest

ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
SESSION = os.path.join(ROOT, "usr", "libexec", "mios", "mios-coderun-session")


def runtime(want="", kvm="/nonexistent/kvm"):
    env = dict(os.environ, MIOS_TOML_ROOT=ROOT, MIOS_CODERUN_KVM_DEVICE=kvm)
    env.pop("MIOS_CODERUN_RUNTIME", None)
    if want:
        env["MIOS_CODERUN_RUNTIME"] = want
    p = subprocess.run(["bash", SESSION, "runtime"], env=env, capture_output=True, text=True)
    return p.returncode, p.stdout.strip(), p.stderr


class Q18(unittest.TestCase):
    def test_simulated_module_deleted(self):
        self.assertFalse(os.path.exists(os.path.join(ROOT, "usr/libexec/mios/virt/microvm_sandbox.py")))

    def test_ssot_keys(self):
        t = open(os.path.join(ROOT, "usr/share/mios/mios.toml")).read()
        sec = t[t.index("\n[sandbox]"):].split("\n[", 2)[1]
        self.assertRegex(sec, r'runtime\s*=\s*"auto"')
        self.assertRegex(sec, r'kvm_device\s*=\s*"/dev/kvm"')

    def test_no_kvm_selects_crun(self):
        self.assertEqual(runtime()[:2], (0, "crun"))

    def test_kvm_selects_krun(self):
        # /dev/null is a readable, writable character device: stands in for /dev/kvm.
        self.assertEqual(runtime(kvm="/dev/null")[:2], (0, "krun"))

    def test_forced_crun_with_kvm_is_flagged(self):
        rc, out, err = runtime("crun", "/dev/null")
        self.assertEqual((rc, out), (0, "crun"))
        self.assertRegex(err, r"krun|crun")
        self.assertIn("forced", err)

    def test_forced_krun_without_kvm_refused(self):
        rc, out, err = runtime("krun")
        self.assertNotEqual(rc, 0)
        self.assertEqual(out, "")
        self.assertIn("refusing", err)

    def test_runtime_rendered_into_dropin(self):
        s = open(SESSION).read()
        self.assertRegex(s, r"GlobalArgs=--runtime=%s")


if __name__ == "__main__":
    unittest.main()
