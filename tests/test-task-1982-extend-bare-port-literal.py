#!/usr/bin/env python3
"""task_1982: check_unit_port_float flags bare mapped ports in systemd units."""
import os, shutil, subprocess, tempfile, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
GATE = os.path.join(ROOT, "automation", "98-drift-checks.sh")
TOML = """[ports]
cockpit_link = 8120
hermes = 8720
[security.nohc_allowlist]
exempt_patterns = [":8720"]
"""


class UnitPortFloat(unittest.TestCase):
    def run_check(self, units, mode="hard", extra_toml=""):
        d = tempfile.mkdtemp(prefix="mios-t1982-")
        self.addCleanup(shutil.rmtree, d, True)
        os.makedirs(os.path.join(d, "usr/share/mios"))
        os.makedirs(os.path.join(d, "usr/lib/systemd/system"))
        with open(os.path.join(d, "usr/share/mios/mios.toml"), "w") as fh:
            fh.write(TOML + extra_toml)
        for name, body in units.items():
            with open(os.path.join(d, "usr/lib/systemd/system", name), "w") as fh:
                fh.write(body)
        env = dict(os.environ, MIOS_DRIFT_CHECK_ROOT=d, MIOS_UNIT_PORT_FLOAT_MODE=mode)
        return subprocess.run(["bash", GATE, "check_unit_port_float"], env=env,
                              capture_output=True, text=True)

    def test_bare_listenstream_fails_hard(self):
        r = self.run_check({"a.socket": "[Socket]\nListenStream=0.0.0.0:8120\n"})
        self.assertNotEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("a.socket:2", r.stderr)

    def test_bare_environment_and_execstart_fail(self):
        r = self.run_check({"b.service": "[Service]\nEnvironment=X=http://127.0.0.1:8120\n"})
        self.assertNotEqual(r.returncode, 0)
        r = self.run_check({"c.service": "[Service]\nExecStart=/bin/x --bind 0.0.0.0:8120\n"})
        self.assertNotEqual(r.returncode, 0)

    def test_bare_numeric_listenstream_fails(self):
        self.assertNotEqual(self.run_check({"d.socket": "[Socket]\nListenStream=8120\n"}).returncode, 0)

    def test_floated_passes(self):
        r = self.run_check({"e.socket": "[Socket]\nListenStream=0.0.0.0:${MIOS_PORTS_COCKPIT_LINK}\n"})
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_unmapped_port_and_comment_pass(self):
        r = self.run_check({"f.service": "[Service]\n# ExecStart=x :8120\nExecStart=/bin/x :4999\n"})
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_allowlist_exemption_honored(self):
        r = self.run_check({"g.service": "[Service]\nEnvironment=U=localhost:8720\n"})
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_soft_mode_reports_but_passes(self):
        r = self.run_check({"h.socket": "[Socket]\nListenStream=0.0.0.0:8120\n"}, mode="soft")
        self.assertEqual(r.returncode, 0)
        self.assertIn("h.socket:2", r.stderr)

    def test_registered_in_gate_index(self):
        src = open(GATE).read()
        self.assertIn("\n    check_unit_port_float\n", src)

    def test_shipped_mode_declared(self):
        self.assertIn("[security.unit_port_float]", open(os.path.join(ROOT, "usr/share/mios/mios.toml")).read())


if __name__ == "__main__":
    unittest.main()
