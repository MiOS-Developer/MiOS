#!/usr/bin/env python3
"""Task 2006: the drift gate fails when the k3s projection is stale vs mios.toml."""
import os, re, shutil, subprocess, tempfile, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
GATE = os.path.join(ROOT, "automation", "98-drift-checks.sh")
GEN = "/usr/bin/mios-gen"


def gate_fn():
    src = open(GATE).read()
    m = re.search(r"^check_k3s_workloads\(\) \{.*?^\}\n", src, re.S | re.M)
    return m.group(0) if m else None


def run_gate(root, native, expect_bin=True):
    fn = gate_fn()
    script = (
        "viol=0; _violation(){ echo VIOLATION; viol=1; }\n"
        f"ROOT={root}\nnative_bin(){{ {'echo ' + native if native else 'return 1'}; }}\n"
        + fn + "check_k3s_workloads\n"
    )
    return subprocess.run(["bash", "-c", script], capture_output=True, text=True)


class K3sGate(unittest.TestCase):
    def test_gate_defined_and_called(self):
        self.assertIsNotNone(gate_fn())
        self.assertRegex(open(GATE).read(), r"(?m)^\s+check_k3s_workloads$")

    def test_soft_skip_without_native_gen(self):
        r = run_gate(ROOT, None)
        self.assertNotIn("VIOLATION", r.stdout)
        self.assertIn("skipped", r.stdout)

    def test_stub_fail_is_violation_pass_is_clean(self):
        d = tempfile.mkdtemp()
        for rc, bad in ((1, True), (0, False)):
            stub = os.path.join(d, "g%d" % rc)
            open(stub, "w").write("#!/bin/sh\nexit %d\n" % rc)
            os.chmod(stub, 0o755)
            self.assertEqual("VIOLATION" in run_gate(ROOT, stub).stdout, bad)

    @unittest.skipUnless(os.access(GEN, os.X_OK), "no native mios-gen")
    def test_real_port_change_without_reprojection_fails(self):
        d = tempfile.mkdtemp(prefix="mios-k3s-gate-")
        os.makedirs(d + "/usr/share/mios")
        shutil.copy(ROOT + "/usr/share/mios/mios.toml", d + "/usr/share/mios/mios.toml")
        shutil.copytree(ROOT + "/usr/share/mios/k3s-workloads", d + "/usr/share/mios/k3s-workloads")
        for sub in ("usr/share/containers",):
            shutil.copytree(os.path.join(ROOT, sub), os.path.join(d, sub))
        if "VIOLATION" in run_gate(d, GEN).stdout:
            shutil.rmtree(d)
            self.skipTest("baseline k3s projection already stale in this tree (not caused by a port change)")
        y = d + "/usr/share/mios/k3s-workloads/open-webui.yaml"
        t = open(y).read()
        self.assertRegex(t, r"\d{4,5}")
        open(y, "w").write(re.sub(r"(port: )(\d+)", lambda m: m.group(1) + str(int(m.group(2)) + 1), t, count=1))
        self.assertIn("VIOLATION", run_gate(d, GEN).stdout)
        shutil.rmtree(d)


if __name__ == "__main__":
    unittest.main()
