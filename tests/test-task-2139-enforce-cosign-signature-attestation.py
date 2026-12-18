#!/usr/bin/env python3
"""Task 2139: k3s admission policy rendered from [security.sigstore]."""
import json, os, subprocess, tempfile, tomllib, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SCRIPT = os.path.join(ROOT, "automation", "36-ceph-k3s.sh")
TOML = os.path.join(ROOT, "usr", "share", "mios", "mios.toml")


def render(toml_text, keys=True):
    with tempfile.TemporaryDirectory() as d:
        t = os.path.join(d, "m.toml")
        open(t, "w").write(toml_text)
        if keys:
            kd = os.path.join(d, "root", "usr/share/pki/containers")
            os.makedirs(kd)
            for k in ("mios-cosign.pub", "mios-cosign-backup.pub"):
                open(os.path.join(kd, k), "w").write("PUBKEY-" + k + "\n")
        out = os.path.join(d, "out")
        os.makedirs(out)
        open(os.path.join(out, "policy.yaml"), "w").write("stale")
        p = subprocess.run(["bash", SCRIPT, "--render-admission", t, os.path.join(d, "root"), out],
                           capture_output=True, text=True)
        files = {n: open(os.path.join(out, n)).read() for n in os.listdir(out)}
        return p, files


class Admission(unittest.TestCase):
    def setUp(self):
        self.base = open(TOML).read()

    def test_ssot_default_off(self):
        adm = tomllib.loads(self.base)["security"]["sigstore"]["admission"]
        self.assertIs(adm["enabled"], False)
        self.assertEqual(adm["failure_action"], "Enforce")

    def test_disabled_renders_nothing_and_removes_stale(self):
        p, files = render(self.base)
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertEqual(files, {})

    def test_enabled_renders_enforcing_policy(self):
        p, files = render(self.base.replace("enabled           = false\noutput_dir", "enabled           = true\noutput_dir", 1))
        self.assertEqual(p.returncode, 0, p.stderr)
        pol = json.loads("".join(l for l in files["policy.yaml"].splitlines(True) if not l.startswith("#")))
        self.assertEqual(pol["kind"], "ClusterPolicy")
        self.assertEqual(pol["spec"]["validationFailureAction"], "Enforce")
        refs = [r["verifyImages"][0]["imageReferences"][0] for r in pol["spec"]["rules"]]
        self.assertEqual(refs, ["ghcr.io/mios-dev/*", "ghcr.io/mios-developer/*"])
        vi = pol["spec"]["rules"][0]["verifyImages"][0]
        self.assertTrue(vi["required"] and vi["verifyDigest"])
        self.assertEqual(len(vi["attestors"][0]["entries"]), 2)
        self.assertEqual(len(vi["attestations"]), 2)
        self.assertIn("kyverno-helmchart.yaml", files)

    def test_missing_key_refuses(self):
        p, files = render(self.base.replace("enabled           = false\noutput_dir", "enabled           = true\noutput_dir", 1), keys=False)
        self.assertNotEqual(p.returncode, 0)
        self.assertIn("refusing", p.stderr)


if __name__ == "__main__":
    unittest.main()
