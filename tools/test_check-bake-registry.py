#!/usr/bin/env python3
# AI-hint: Tests of check-bake-registry.py (task 2278): the bake-plan registry proof resolves digests, records them, and never skips silently.
"""Task 2278: the bake-plan registry proof resolves digests, records them, and never skips silently."""
import os, subprocess, sys, tempfile, unittest, tomllib

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TOOL = os.path.join(ROOT, "tools/check-bake-registry.py")
GOOD = "sha256:" + "a" * 64
TOML = """[build.bake]
core = ["docker.io/x/ok:1", "localhost/mios-sys", "ghcr.io/x/ok:2"]
[build.bake.registry_proof]
optin_env = "MIOS_BAKE_REGISTRY_PROOF"
sbom = "sbom/d.tsv"
timeout_s = 5
network_error_regex = "no such host|dial tcp"
"""


class T(unittest.TestCase):
    def setUp(self):
        self.d = tempfile.TemporaryDirectory()
        self.root = self.d.name
        os.makedirs(self.root + "/usr/share/mios")
        open(self.root + "/usr/share/mios/mios.toml", "w").write(TOML)
        self.bin = self.root + "/bin"
        os.makedirs(self.bin)
        self.addCleanup(self.d.cleanup)

    def stub(self, body):
        p = self.bin + "/skopeo"
        open(p, "w").write("#!/bin/sh\n" + body)
        os.chmod(p, 0o755)

    def run_tool(self, optin=True, require=False):
        env = {"PATH": self.bin + ":/usr/bin:/bin" if os.path.exists(self.bin + "/skopeo") else "/nonexistent"}
        if optin:
            env["MIOS_BAKE_REGISTRY_PROOF"] = "1"
        if require:
            env["MIOS_DRIFT_REQUIRE_TOOLS"] = "1"
        return subprocess.run([sys.executable, TOOL, "--root", self.root], env=env, capture_output=True, text=True)

    def sbom(self):
        return open(self.root + "/sbom/d.tsv").read()

    def test_resolves_and_records(self):
        self.stub(f"echo {GOOD}\n")
        r = self.run_tool()
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.sbom(), f"image\tdigest\ndocker.io/x/ok:1\t{GOOD}\nghcr.io/x/ok:2\t{GOOD}\n")
        self.assertIn("[local] localhost/mios-sys", r.stderr)

    def test_missing_manifest_fails_always(self):
        self.stub("echo 'manifest unknown' >&2; exit 1\n")
        self.assertEqual(self.run_tool().returncode, 1)

    def test_malformed_digest_fails(self):
        self.stub("echo sha256:short\n")
        self.assertEqual(self.run_tool().returncode, 1)

    def test_network_absent_is_loud_skip_then_fail_when_required(self):
        self.stub("echo 'dial tcp: no such host' >&2; exit 1\n")
        r = self.run_tool()
        self.assertEqual(r.returncode, 0)
        self.assertIn("SKIPPED", r.stderr)
        self.assertIn("NOT RUN", r.stderr)
        r = self.run_tool(require=True)
        self.assertEqual(r.returncode, 1)
        self.assertIn("FAIL", r.stderr)

    def test_no_skopeo_and_no_optin(self):
        for kw in ({}, {"optin": False}):
            r = self.run_tool(**kw) if kw else self.run_tool()
            self.assertEqual(r.returncode, 0)
            self.assertIn("SKIPPED", r.stderr)
            self.assertEqual(self.run_tool(require=True, **kw).returncode, 1)

    def test_partial_network_failure_fails(self):
        self.stub(f'case "$4" in *ghcr*) echo "dial tcp" >&2; exit 1;; *) echo {GOOD};; esac\n')
        self.assertEqual(self.run_tool().returncode, 1)

    def test_ssot_declares_the_gate(self):
        cfg = tomllib.load(open(ROOT + "/usr/share/mios/mios.toml", "rb"))["build"]["bake"]["registry_proof"]
        for k in ("optin_env", "sbom", "timeout_s", "network_error_regex"):
            self.assertIn(k, cfg)


if __name__ == "__main__":
    unittest.main()
