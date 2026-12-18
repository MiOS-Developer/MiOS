#!/usr/bin/env python3
"""task_1627: miosd record-version / capture-quadlet-digests and the common.sh wrapper."""
import json, os, subprocess, tempfile, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BIN = Path(os.environ.get("MIOSD", "/var/tmp/mios-lane-x570-t1627/target/debug/miosd"))
HDR = "component\tversion\tresolved_to\trecorded_at"


def run(cmd, **env):
    return subprocess.run(cmd, capture_output=True, text=True, env=dict(os.environ, **env))


class T(unittest.TestCase):
    def setUp(self):
        self.d = tempfile.TemporaryDirectory()
        self.m = str(Path(self.d.name) / "v.tsv")

    def tearDown(self):
        self.d.cleanup()

    def test_source_registered(self):
        src = (ROOT / "src/mios-rs/mios-build/src/version_manifest.rs").read_text()
        self.assertIn("pub fn run_record", src)
        main = (ROOT / "src/mios-rs/miosd/src/main.rs").read_text()
        self.assertIn("RecordVersion", main)
        self.assertIn("CaptureQuadletDigests", main)
        self.assertIn("record-version", (ROOT / "automation/lib/common.sh").read_text())

    @unittest.skipUnless(BIN.exists(), "miosd not built")
    def test_record_tsv_and_json(self):
        r = run([str(BIN), "record-version", "kernel", "6.1", "from base"], MIOS_VERSION_MANIFEST=self.m)
        self.assertEqual(r.returncode, 0, r.stderr)
        run([str(BIN), "record-version", "mios", "1.0"], MIOS_VERSION_MANIFEST=self.m)
        lines = Path(self.m).read_text().splitlines()
        self.assertEqual(lines[0], HDR)
        self.assertEqual(len(lines), 3)
        self.assertEqual(lines[1].split("\t")[:3], ["kernel", "6.1", "from base"])
        self.assertEqual(len(lines[2].split("\t")), 4)
        js = json.loads(Path(self.m + ".json").read_text())
        self.assertEqual([x["component"] for x in js], ["kernel", "mios"])

    @unittest.skipUnless(BIN.exists(), "miosd not built")
    def test_malformed_rejected(self):
        for args in (["", "1"], ["a", ""], ["a\tb", "1"], ["a", "1\n2"], ["only"]):
            r = run([str(BIN), "record-version", *args], MIOS_VERSION_MANIFEST=self.m)
            self.assertNotEqual(r.returncode, 0, args)
        self.assertFalse(Path(self.m).exists())

    @unittest.skipUnless(BIN.exists(), "miosd not built")
    def test_wrapper_uses_binary(self):
        r = run(["bash", "-c", f"source {ROOT}/automation/lib/common.sh; record_version foo 2 bar"],
                MIOS_VERSION_MANIFEST=self.m, MIOS_MIOSD=str(BIN))
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertTrue(Path(self.m + ".json").exists())

    @unittest.skipUnless(BIN.exists(), "miosd not built")
    def test_capture_no_subjects(self):
        r = run([str(BIN), "capture-quadlet-digests", "--dir", self.d.name], MIOS_VERSION_MANIFEST=self.m)
        self.assertEqual(r.returncode, 125)


if __name__ == "__main__":
    unittest.main()
