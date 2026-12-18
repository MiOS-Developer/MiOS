#!/usr/bin/env python3
"""check_langx_shim_retirement: a rust-defaulted verb may not keep a fat bash body."""
import os, re, shutil, subprocess, tempfile, unittest

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
GATE = os.path.join(REPO, "automation", "98-drift-checks.sh")
TOML = os.path.join(REPO, "usr", "share", "mios", "mios.toml")
SHIM = "#!/bin/bash\nexec /usr/libexec/mios/mios-foo \"$@\"\n"
FAT = "#!/bin/bash\n" + "".join("echo step %d\n" % i for i in range(30))
PORTED = ('\n[langx.ported.foo]\ntoggle = "use_compiled_ainode"\n'
          'bash = "usr/libexec/mios/foo"\nfixture = "tests/golden/foo.json"\n')


class T(unittest.TestCase):
    def run_check(self, extra="", files=None, retired=None):
        d = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, d, True)
        os.makedirs(os.path.join(d, "usr/share/mios"))
        txt = open(TOML).read()
        if retired is not None:
            txt = txt.replace("retired = []", "retired = %s" % retired, 1)
        open(os.path.join(d, "usr/share/mios/mios.toml"), "w").write(txt + extra)
        for rel, body in (files or {}).items():
            os.makedirs(os.path.dirname(os.path.join(d, rel)), exist_ok=True)
            open(os.path.join(d, rel), "w").write(body)
        env = dict(os.environ, MIOS_DRIFT_CHECK_ROOT=d, MIOS_DRIFT_CHECK_SOFT="0")
        r = subprocess.run(["bash", GATE, "check_langx_shim_retirement"],
                           env=env, capture_output=True, text=True, timeout=120)
        return r.returncode, r.stdout + r.stderr

    def test_current_tree_passes(self):
        rc, out = self.run_check()
        self.assertEqual(rc, 0, out)
        self.assertIn("no rust-defaulted verb", out)

    def test_shim_with_fixture_passes(self):
        rc, out = self.run_check(PORTED, {"usr/libexec/mios/foo": SHIM, "tests/golden/foo.json": "{}"})
        self.assertEqual(rc, 0, out)

    def test_fat_bash_body_fails(self):
        rc, out = self.run_check(PORTED, {"usr/libexec/mios/foo": FAT, "tests/golden/foo.json": "{}"})
        self.assertNotEqual(rc, 0, out)
        self.assertIn("shim limit", out)

    def test_missing_fixture_fails(self):
        rc, out = self.run_check(PORTED, {"usr/libexec/mios/foo": SHIM})
        self.assertNotEqual(rc, 0, out)
        self.assertIn("fixture missing", out)

    def test_retired_tool_reappearing_with_logic_fails(self):
        rc, out = self.run_check(retired='["usr/libexec/mios/gone"]',
                                 files={"usr/libexec/mios/gone": FAT})
        self.assertNotEqual(rc, 0, out)
        self.assertIn("retired tool reappeared", out)

    def test_retired_tool_absent_passes(self):
        rc, out = self.run_check(retired='["usr/libexec/mios/gone"]')
        self.assertEqual(rc, 0, out)

    def test_small_body_with_logic_fails(self):
        rc, out = self.run_check(PORTED, {"usr/libexec/mios/foo": "#!/bin/bash\nif [ -f x ]; then rm x; fi\n",
                                          "tests/golden/foo.json": "{}"})
        self.assertNotEqual(rc, 0, out)

    def test_gate_registered(self):
        self.assertRegex(open(GATE).read(), r"(?m)^    check_langx_shim_retirement$")


if __name__ == "__main__":
    unittest.main()
