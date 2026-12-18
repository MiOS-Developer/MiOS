#!/usr/bin/env python3
"""task 2484: port-fallbacks gate fails on an unrendered key and on a disagreeing literal."""
import importlib.util, os, subprocess, sys, tempfile, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
GATE = os.path.join(ROOT, "tools", "check-ssot.py")
TOML = '[ports]\nagent_pipe = 8091\nstale_fallbacks = []\n'

def run(unit):
    with tempfile.TemporaryDirectory() as d:
        os.makedirs(os.path.join(d, "usr/share/mios"))
        os.makedirs(os.path.join(d, "usr/libexec/mios"))
        open(os.path.join(d, "usr/share/mios/mios.toml"), "w").write(TOML)
        open(os.path.join(d, "usr/libexec/mios/x.sh"), "w").write(unit)
        r = subprocess.run([sys.executable, GATE, "port-fallbacks"], capture_output=True,
                           text=True, env=dict(os.environ, MIOS_DRIFT_ROOT=d))
        return r.returncode, r.stderr

class T(unittest.TestCase):
    def test_agreeing_passes(self):
        self.assertEqual(run('p=${MIOS_PORT_AGENT_PIPE:-8091}\n')[0], 0)
    def test_unrendered_key_fails(self):
        rc, err = run('p=${MIOS_PORT_NOT_RENDERED:-9999}\n')
        self.assertEqual(rc, 1); self.assertIn("not_rendered", err)
    def test_disagreeing_fails(self):
        rc, err = run('p=${MIOS_PORT_AGENT_PIPE:-1234}\n')
        self.assertEqual(rc, 1); self.assertIn("SSOT says 8091", err)
    def test_comment_ignored(self):
        self.assertEqual(run('# ${MIOS_PORT_NOT_RENDERED:-9999}\n')[0], 0)
    def test_real_tree_passes(self):
        r = subprocess.run([sys.executable, GATE, "port-fallbacks"], capture_output=True,
                           text=True, env=dict(os.environ, MIOS_DRIFT_ROOT=ROOT))
        self.assertEqual(r.returncode, 0, r.stderr)

if __name__ == "__main__":
    unittest.main()
