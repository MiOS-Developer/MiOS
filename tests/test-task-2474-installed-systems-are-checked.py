#!/usr/bin/env python3
"""Task 2474: install-provenance record from media and verify against running image."""
import json, os, shutil, subprocess, tarfile, tempfile, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
MIOSD = ROOT / "tools/lib/miosd.sh"


class T(unittest.TestCase):
    def setUp(self):
        self.d = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.d, True)
        self.rec = self.d / "rec.json"
        self.media = self.d / "m.tar"
        idx = self.d / "index.json"
        idx.write_text('{"manifests":[1]}')
        with tarfile.open(self.media, "w") as t:
            t.add(idx, "index.json")

    def bootc(self, digest):
        f = self.d / "bootc"
        out = json.dumps({"status": {"booted": {"image": {"imageDigest": digest}}}})
        f.write_text(f"#!/bin/sh\necho '{out}'\n")
        f.chmod(0o755)
        return str(f)

    def run_tool(self, *a, bootc="/nonexistent"):
        env = dict(os.environ, MIOS_INSTALL_PROVENANCE_RECORD=str(self.rec),
                   MIOS_INSTALL_PROVENANCE_BOOTC=bootc)
        r = subprocess.run(["bash", str(MIOSD), "mios-install-provenance", *a], env=env,
                           capture_output=True, text=True)
        if r.returncode == 127:
            self.skipTest(r.stderr.strip())
        return r

    def test_match(self):
        d = self.run_tool("record", str(self.media)).stdout.strip()
        r = self.run_tool("verify", bootc=self.bootc(d))
        self.assertEqual(r.returncode, 0, r.stdout)

    def test_mismatch(self):
        self.run_tool("record", str(self.media))
        r = self.run_tool("verify", bootc=self.bootc("sha256:" + "0" * 64))
        self.assertEqual(r.returncode, 1)

    def test_no_record_and_no_running(self):
        self.assertEqual(self.run_tool("verify", bootc=self.bootc("sha256:a")).returncode, 2)
        self.run_tool("record", str(self.media))
        self.assertEqual(self.run_tool("verify").returncode, 2)

    def test_verb_registered(self):
        t = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
        self.assertIn("mios-install-provenance", t["verbs"]["verify_install_image"]["cmd"])


if __name__ == "__main__":
    unittest.main()
