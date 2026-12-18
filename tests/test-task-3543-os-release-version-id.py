#!/usr/bin/env python3
"""task_3543: os-release VERSION_ID follows the base (versions.fedora); MiOS's
release is IMAGE_VERSION. Run: python3 tests/test-task-3543-os-release-version-id.py"""
import os, re, shutil, subprocess, tempfile, unittest, tomllib

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
OSR = "usr/lib/os-release"


def rd(rel):
    with open(os.path.join(ROOT, rel), encoding="utf-8") as f:
        return f.read()


def fields(text):
    return {k: v.strip('"') for k, v in (l.split("=", 1) for l in text.splitlines() if "=" in l)}


def ssot():
    t = tomllib.loads(rd("usr/share/mios/mios.toml"))
    return t["meta"]["mios_version"], str(t["versions"]["fedora"])


def gate(osr_text):
    """Run check_version_ssot from bash against a scratch copy of the inputs."""
    d = tempfile.mkdtemp(prefix="t3543-")
    try:
        for rel in (OSR, "VERSION", "usr/share/mios/mios.toml", "automation/98-drift-checks.sh"):
            os.makedirs(os.path.dirname(os.path.join(d, rel)), exist_ok=True)
            shutil.copy(os.path.join(ROOT, rel), os.path.join(d, rel))
        with open(os.path.join(d, OSR), "w") as f:
            f.write(osr_text)
        r = subprocess.run(["bash", "automation/98-drift-checks.sh", "check_version_ssot"], cwd=d,
                           env={**os.environ, "MIOS_DRIFT_ROOT": d, "MIOS_DRIFT_CHECK_ROOT": d},
                           capture_output=True, text=True)
        return r.stdout + r.stderr
    finally:
        shutil.rmtree(d, ignore_errors=True)


class VersionId(unittest.TestCase):
    def test_source_os_release(self):
        mios, fedora = ssot()
        f = fields(rd(OSR))
        self.assertEqual(f["VERSION_ID"], fedora)
        self.assertEqual(f["IMAGE_VERSION"], mios)
        self.assertLessEqual(f["VERSION_ID"].count("."), 1)  # bootc-image-builder parse

    def test_gate_flags_mios_release_as_version_id(self):
        text = rd(OSR)
        bad = re.sub(r'(?m)^VERSION_ID=.*', 'VERSION_ID="0.3.0"', text)
        self.assertIn("os-release VERSION_ID = [0.3.0]", gate(bad))  # negative

    def test_gate_accepts_upstream_version_id(self):
        self.assertNotIn("os-release VERSION_ID", gate(rd(OSR)))

    def test_gate_flags_wrong_image_version(self):
        bad = re.sub(r'(?m)^IMAGE_VERSION=.*', 'IMAGE_VERSION="9.9.9"', rd(OSR))
        self.assertIn("os-release IMAGE_VERSION = [9.9.9]", gate(bad))  # negative

    def test_finalizer_does_not_stamp_version_id(self):
        # finalize-osrelease (miosd main.rs) must leave VERSION_ID alone.
        src = rd("src/mios-rs/miosd/src/main.rs")
        m = re.search(r'starts_with\("VERSION_ID="\)\s*\{\s*new_lines\.push\(format!\("VERSION_ID=\\"\{\}\\"", ver\)\)', src)
        self.assertIsNone(m, "finalize-osrelease still writes VERSION_ID=<MiOS version>")


if __name__ == "__main__":
    unittest.main()
