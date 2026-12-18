#!/usr/bin/env python3
"""Task 2421: the privileged roster is derived from the unit files, not trusted."""
import os, shutil, subprocess, sys, tempfile, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
GATE = os.path.join(ROOT, "tools", "check-runtime.py")


def run(root):
    env = dict(os.environ, MIOS_DRIFT_ROOT=root)
    return subprocess.run([sys.executable, GATE, "privileged-quadlets"], env=env,
                          capture_output=True, text=True)


class T(unittest.TestCase):
    def setUp(self):
        self.d = tempfile.mkdtemp(prefix="mios-t2421-")
        for rel in ("usr/share/mios/mios.toml",):
            os.makedirs(os.path.join(self.d, os.path.dirname(rel)), exist_ok=True)
            shutil.copy(os.path.join(ROOT, rel), os.path.join(self.d, rel))
        shutil.copytree(os.path.join(ROOT, "usr/share/containers/systemd"),
                        os.path.join(self.d, "usr/share/containers/systemd"))
        self.q = os.path.join(self.d, "usr/share/containers/systemd")

    def tearDown(self):
        shutil.rmtree(self.d, ignore_errors=True)

    def unit(self, name, body):
        with open(os.path.join(self.q, name), "w") as f:
            f.write(body)

    def test_tree_conforms(self):
        r = run(self.d)
        self.assertEqual(r.returncode, 0, r.stdout)

    def test_unlisted_privileged_unit_fails(self):
        self.unit("mios-scratch-evil.container",
                  "[Container]\nImage=x\nUser=900\nGroup=900\nPodmanArgs=--privileged\n")
        r = run(self.d)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("mios-scratch-evil.container", r.stdout)

    def test_unlisted_capability_on_nonroot_unit_fails(self):
        self.unit("mios-scratch-cap.container",
                  "[Container]\nImage=x\nUser=900\nAddCapability=CAP_SYS_ADMIN\n")
        r = run(self.d)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("mios-scratch-cap.container", r.stdout)

    def test_privileged_true_on_nonroot_unit_fails(self):
        self.unit("mios-scratch-priv.container", "[Container]\nImage=x\nUser=900\nPrivileged=true\n")
        self.assertNotEqual(run(self.d).returncode, 0)

    def test_unprivileged_unit_passes(self):
        self.unit("mios-scratch-ok.container", "[Container]\nImage=x\nUser=900\nAddDevice=\n")
        self.assertEqual(run(self.d).returncode, 0)

    def test_declared_elevated_unit_passes(self):
        # an elevated entry in the declared list covers its unit
        self.unit("mios-login-vote.container", "[Container]\nImage=x\nUser=900\nNetwork=host\n")
        self.assertEqual(run(self.d).returncode, 0)


if __name__ == "__main__":
    unittest.main()
