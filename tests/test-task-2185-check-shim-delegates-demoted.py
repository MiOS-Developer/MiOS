#!/usr/bin/env python3
# AI-hint: Task 2185 test: check-shim-delegates passes a shim that execs its workspace-member crate and fails non-dispatching, non-member and missing ones.
# AI-related: tools/check-shim-delegates.py, usr/share/mios/mios.toml, automation/98-drift-checks.sh
import os
import subprocess
import sys
import tempfile
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TOOL = os.path.join(ROOT, "tools", "check-shim-delegates.py")
GOOD = '#!/usr/bin/env bash\nexec "${MIOS_FOO_BIN:-/usr/libexec/mios/mios-foo}" "$@"\n'


def run(root):
    env = dict(os.environ, MIOS_DRIFT_ROOT=root)
    return subprocess.run([sys.executable, TOOL], env=env, capture_output=True, text=True)


def scaffold(root, shim, members='"mios-foo"', crate="mios-foo", src=True):
    def w(rel, txt):
        p = os.path.join(root, rel)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        with open(p, "w") as f:
            f.write(txt)
    w("usr/share/mios/mios.toml", '[langx.ported.foo]\ntoggle = "t"\nfixture = "x"\n'
      'bash = "usr/libexec/mios/foo"\ncrate = "%s"\n' % crate)
    w("tools/native/Cargo.toml", "[workspace]\nmembers = [%s]\n" % members)
    w("tools/native/mios-foo/Cargo.toml", '[package]\nname = "mios-foo"\n')
    if src:
        w("tools/native/mios-foo/src/main.rs", "fn main(){}\n")
    if shim is not None:
        w("usr/libexec/mios/foo", shim)


class T(unittest.TestCase):
    def check(self, ok, needle="", shim=GOOD, **kw):
        with tempfile.TemporaryDirectory() as d:
            scaffold(d, shim, **kw)
            r = run(d)
            self.assertEqual(r.returncode == 0, ok, r.stdout + r.stderr)
            self.assertIn(needle, r.stdout)

    def test_thin_shim_passes(self):
        self.check(True, "1 ported")

    def test_bare_name_passes(self):
        self.check(True, shim='#!/usr/bin/env bash\nexec mios-foo "$@"\n')

    def test_no_exec_fails(self):
        self.check(False, "no `exec` line", shim='#!/usr/bin/env bash\n/usr/libexec/mios/mios-foo "$@"\n')

    def test_other_binary_fails(self):
        self.check(False, "no `exec` line", shim="#!/usr/bin/env bash\nexec /usr/bin/true\n")

    def test_comment_does_not_count(self):
        self.check(False, "no `exec` line", shim="#!/usr/bin/env bash\n# exec mios-foo\nexec /usr/bin/true\n")

    def test_not_member_fails(self):
        self.check(False, "not a workspace member", members='"other"')

    def test_no_src_fails(self):
        self.check(False, "no src/main.rs", src=False)

    def test_missing_shim_fails(self):
        self.check(False, "is missing", shim=None)

    def test_real_tree_passes(self):
        r = run(ROOT)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("2 ported", r.stdout)

    def test_gate_registered(self):
        with open(os.path.join(ROOT, "automation", "98-drift-checks.sh")) as f:
            self.assertIn("\n    _run_check check_shim_delegates\n", f.read())


if __name__ == "__main__":
    unittest.main()
