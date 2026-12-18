#!/usr/bin/env python3
"""task_3162: capabilities carry a role shape; guest archetypes cannot claim Blade-plane ones."""
import os, subprocess, sys, tempfile, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TOML = os.path.join(ROOT, "usr/share/mios/mios.toml")
GATE = os.path.join(ROOT, "tools/check-plane-boundary.py")


def run(toml):
    return subprocess.run([sys.executable, GATE, toml], capture_output=True, text=True)


def mutated(old, new):
    text = open(TOML).read()
    assert text.count(old) == 1, old
    d = tempfile.mkdtemp()
    p = os.path.join(d, "mios.toml")
    open(p, "w").write(text.replace(old, new))
    return p


class PlaneBoundary(unittest.TestCase):
    def test_tree_clean(self):
        r = run(TOML)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_three_shapes_declared(self):
        t = open(TOML).read()
        for s in ("universal-per-Blade", "singleton-across-Blades", "guest-plane"):
            self.assertIn(f"[blade.role_shapes.{s}]", t)

    def test_guest_claims_blade_capability(self):
        p = mutated('headless   = ["service-plane"]', 'headless   = ["service-plane", "gpu-serving"]')
        r = run(p)
        self.assertEqual(r.returncode, 1)
        self.assertIn("headless", r.stdout)
        self.assertIn("gpu-serving", r.stdout)
        self.assertIn("claims Blade-plane", r.stdout)

    def test_capability_without_shape(self):
        p = mutated('agent-browser = "guest-plane"\n', '')
        r = run(p)
        self.assertEqual(r.returncode, 1)
        self.assertIn("agent-browser is granted but has no shape", r.stdout)

    def test_stale_shape(self):
        p = mutated('agent-browser = "guest-plane"\n', 'agent-browser = "guest-plane"\nradio = "universal-per-Blade"\n')
        r = run(p)
        self.assertEqual(r.returncode, 1)
        self.assertIn("radio has a shape but no archetype", r.stdout)


if __name__ == "__main__":
    unittest.main()
