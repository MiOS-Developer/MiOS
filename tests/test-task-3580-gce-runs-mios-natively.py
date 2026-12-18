#!/usr/bin/env python3
"""task 3580: gce-ignition refuses an image ref the first-boot rebase could never pull."""
import json, os, shutil, subprocess, tempfile, tomllib, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SSOT = os.path.join(ROOT, "usr/share/mios/mios.toml")
BOOT = os.path.join(ROOT, ".devcontainer/cloud-shell/bootstrap.sh")
DIGEST = "ghcr.io/mios-developer/mios@sha256:" + "ab" * 32


class T(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="t3580-")
        self.addCleanup(shutil.rmtree, self.tmp, True)

    def render(self, ref):
        text = open(SSOT, encoding="utf-8").read()
        with open(SSOT, "rb") as fh:
            cur = tomllib.load(fh)["image"]["ref"]
        path = os.path.join(self.tmp, "vendor.toml")
        open(path, "w", encoding="utf-8").write(text.replace(f'ref            = "{cur}"', f'ref            = "{ref}"', 1))
        env = {k: v for k, v in os.environ.items() if not k.startswith("MIOS_")}
        env.update(MIOS_VENDOR_TOML=path, MIOS_VENDOR_TOML_D=self.tmp + "/n.d",
                   MIOS_HOST_TOML=self.tmp + "/h.toml", MIOS_HOST_TOML_D=self.tmp + "/h.d",
                   MIOS_USER_TOML=self.tmp + "/u.toml", MIOS_USER_TOML_D=self.tmp + "/u.d",
                   MIOS_DEPLOYMENT_CLOUD_STATE_DIRECTORY=self.tmp + "/s")
        return subprocess.run(["bash", BOOT, "gce-ignition"], capture_output=True, text=True, env=env)

    def test_pattern_in_ssot(self):
        with open(SSOT, "rb") as fh:
            self.assertTrue(tomllib.load(fh)["deployment"]["cloud"]["gce"]["image_ref_pattern"])

    def test_published_ref_and_digest_render(self):
        for ref in ("ghcr.io/mios-developer/mios:latest", DIGEST):
            r = self.render(ref)
            self.assertEqual(0, r.returncode, r.stderr)
            self.assertIn("ignition", json.loads(r.stdout))

    def test_unknown_ref_refused(self):
        for ref in ("not a ref", "UPPER/Case:x", "ghcr.io/x/y@sha256:zz", "nohost"):
            r = self.render(ref)
            self.assertNotEqual(0, r.returncode, ref)
            self.assertRegex(r.stderr, r"(?i)ignition|rebase")
            self.assertEqual("", r.stdout)


if __name__ == "__main__":
    unittest.main()
