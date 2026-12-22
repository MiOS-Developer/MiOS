#!/usr/bin/env python3
"""task_3530: `mios build` names the package and SSOT key of a missing build dependency."""
import os
import pathlib
import shutil
import subprocess
import tempfile
import tomllib
import unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
TOML = ROOT / "usr/share/mios/mios.toml"


class BuildDeps(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.bin = pathlib.Path(self.tmp.name, "bin")
        self.bin.mkdir()
        self.addCleanup(self.tmp.cleanup)

    def run_tool(self, toml):
        # PATH holds only the stubs and what the runner itself calls; none of these is a build tool.
        for n in ("dirname", "grep"):
            (self.bin / n).symlink_to(shutil.which(n))
        env = {n: os.environ[n] for n in ("MIOS_MIOSD_BIN", "MIOS_NATIVE_BIN_DIR") if n in os.environ}
        env["PATH"] = str(self.bin)
        r = subprocess.run([shutil.which("bash"), str(ROOT / "tools/lib/miosd.sh"), "mios-build-deps", str(toml)],
                           capture_output=True, text=True, env=env)
        if r.returncode == 127:
            self.skipTest(r.stderr.strip())
        return r

    def stub(self, names):
        for n in names:
            f = self.bin / n
            f.write_text("#!/bin/sh\n")
            f.chmod(0o755)

    def test_ssot_table_matches_package_list(self):
        d = tomllib.loads(TOML.read_text())
        tools = d["build"]["selfhost"]["tools"]
        pkgs = set(d["packages"]["self-build"]["pkgs"])
        self.assertTrue(tools)
        for pkg in tools.values():
            self.assertIn(pkg, pkgs)

    def test_all_present_passes(self):
        d = tomllib.loads(TOML.read_text())
        self.stub(d["build"]["selfhost"]["tools"])
        r = self.run_tool(TOML)
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_missing_names_package_and_key(self):
        d = tomllib.loads(TOML.read_text())
        self.stub(t for t in d["build"]["selfhost"]["tools"] if t != "buildah")
        r = self.run_tool(TOML)
        self.assertEqual(r.returncode, 1)
        self.assertRegex(r.stderr, r"missing build dependency: buildah \(package buildah\)")
        self.assertIn("packages.self-build.pkgs", r.stderr)

    def test_package_dropped_from_ssot_says_add(self):
        d = tomllib.loads(TOML.read_text())
        self.stub(t for t in d["build"]["selfhost"]["tools"] if t != "buildah")
        scratch = pathlib.Path(self.tmp.name, "mios.toml")
        scratch.write_text(TOML.read_text().replace('"rpm-sign", "createrepo_c", "gnupg2", "buildah",',
                                                    '"rpm-sign", "createrepo_c", "gnupg2",'))
        r = self.run_tool(scratch)
        self.assertEqual(r.returncode, 1)
        self.assertIn("add it", r.stderr)

    def test_driver_calls_preflight_before_bake(self):
        s = (ROOT / "usr/libexec/mios/mios-build-driver").read_text()
        self.assertLess(s.index("mios-build-deps"), s.index("sudo podman build"))


if __name__ == "__main__":
    unittest.main()
