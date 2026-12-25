#!/usr/bin/env python3
# AI-hint: task_2155 -- MIOS_SBOM_ASSERT=1 makes 90-generate-sbom.sh a fail-closed publish gate; bake mode stays degrade-open.
# AI-related: automation/90-generate-sbom.sh, usr/share/mios/mios.toml
"""Run: python3 tests/test-task-2155-non-empty-sbom-fail.py"""
import json, os, pathlib, subprocess, tempfile, unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "automation" / "90-generate-sbom.sh"
TOML = ROOT / "usr" / "share" / "mios" / "mios.toml"
TSVS = ["binaries.tsv", "bound-images.tsv", "models.tsv"]


def populate(art):
    art.mkdir(parents=True)
    (art / "mios-sbom-1.cyclonedx.json").write_text(json.dumps(
        {"bomFormat": "CycloneDX", "components": [{"name": "x"}]}))
    (art / "mios-sbom-1.spdx.txt").write_text("SPDXVersion: SPDX-2.3\n")
    for t in TSVS:
        (art / t).write_text("a\tb\tc\n")


def run(usr, assert_mode):
    env = dict(os.environ, MIOS_USR_DIR=str(usr), MIOS_TOML=str(TOML),
               MIOS_SBOM_PY_FREEZE_FILE="/dev/null", PATH="/usr/bin:/bin")
    # The script starts the installed reader; here its place is taken by this checkout's.
    getter = usr.parent / "getter"
    getter.write_text(f"#!/bin/sh\nexec bash '{ROOT}/tools/lib/native.sh' mios-toml-get \"$@\"\n")
    getter.chmod(0o755)
    env["MIOS_TOML_GET"] = str(getter)
    if assert_mode:
        env["MIOS_SBOM_ASSERT"] = "1"
    else:
        env["MIOS_SBOM_PY_ONLY"] = "1"
    return subprocess.run(["bash", str(SCRIPT)], env=env, capture_output=True, text=True, timeout=120)


class Gate(unittest.TestCase):
    def setUp(self):
        self.d = tempfile.TemporaryDirectory()
        self.usr = pathlib.Path(self.d.name) / "usr"
        self.art = self.usr / "artifacts" / "sbom"
        populate(self.art)

    def tearDown(self):
        self.d.cleanup()

    def test_complete_passes(self):
        p = run(self.usr, True)
        self.assertEqual(p.returncode, 0, p.stderr)

    def test_missing_each_file_fails(self):
        for f in ["mios-sbom-1.cyclonedx.json", "mios-sbom-1.spdx.txt"] + TSVS:
            (self.art / f).rename(self.art / (f + ".bak"))
            p = run(self.usr, True)
            self.assertEqual(p.returncode, 1, f)
            (self.art / (f + ".bak")).rename(self.art / f)

    def test_empty_fails(self):
        for f in ["mios-sbom-1.spdx.txt"] + TSVS:
            (self.art / f).write_text("")
            self.assertEqual(run(self.usr, True).returncode, 1, f)
            populate_one = {"mios-sbom-1.spdx.txt": "SPDXVersion: x\n"}.get(f, "a\tb\n")
            (self.art / f).write_text(populate_one)
        (self.art / "mios-sbom-1.cyclonedx.json").write_text(
            json.dumps({"bomFormat": "CycloneDX", "components": []}))
        self.assertEqual(run(self.usr, True).returncode, 1)

    def test_no_dir_fails(self):
        self.assertEqual(run(pathlib.Path(self.d.name) / "none", True).returncode, 1)

    def test_bake_mode_degrades_open(self):
        (self.art / "binaries.tsv").unlink()
        self.assertEqual(run(self.usr, False).returncode, 0)


if __name__ == "__main__":
    unittest.main()
