#!/usr/bin/env python3
# AI-hint: task_239 test: MiOS-Data stages every `just all` disk artifact from the dirs named in mios.toml.
# AI-related: installation/mios-common.sh, usr/share/mios/mios.toml
"""Runs the stager's artifact-copy hunk against a scratch tree."""
import os, re, subprocess, tempfile, tomllib, unittest

ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
SH = open(os.path.join(ROOT, "installation", "mios-common.sh")).read()
TOML = os.path.join(ROOT, "usr", "share", "mios", "mios.toml")


def _hunk():
    fn = re.search(r"^mios_field_toml_value\(\) \{.*?^\}\n", SH, re.S | re.M).group(0)
    m = re.search(r"( *# \[field\.data_partition\]\.artifact_dirs.*?\n        done\n)", SH, re.S)
    return fn, (m.group(1) if m else "")


def _run(toml_path, files):
    fn, hunk = _hunk()
    with tempfile.TemporaryDirectory() as d:
        for f in files:
            os.makedirs(os.path.dirname(os.path.join(d, f)), exist_ok=True)
            open(os.path.join(d, f), "w").write("x")
        img = os.path.join(d, "images"); os.makedirs(img)
        script = f'{fn}\nrepoDir=""; ssotFiles=("{toml_path}"); imagesDir="{img}"\ncd "{d}"\n{hunk}\n'
        subprocess.run(["bash", "-c", script], check=True, capture_output=True)
        return sorted(os.listdir(img))


FILES = ["build/mios.vhdx", "build/raw/disk.raw", "build/iso/mios.iso", "build/qcow2/d.qcow2",
         "build/vhdx/mios-1.vhdx", "build/wsl2/mios-rootfs.tar.gz", "build/oci-archive/mios-1.tar",
         "build/raw/notes.txt"]


class T(unittest.TestCase):
    def test_toml_keys(self):
        dp = tomllib.load(open(TOML, "rb"))["field"]["data_partition"]
        self.assertIn("build/wsl2", dp["artifact_dirs"].split())
        self.assertIn("gz", dp["artifact_exts"].split())

    def test_stages_all_artifacts(self):
        self.assertEqual(_run(TOML, FILES),
                         ["d.qcow2", "disk.raw", "mios-1.vhdx", "mios-rootfs.tar.gz", "mios.iso", "mios.vhdx"])

    def test_negative_oci_and_foreign_files_not_staged(self):
        got = _run(TOML, FILES)
        self.assertNotIn("mios-1.tar", got)
        self.assertNotIn("notes.txt", got)

    def test_negative_dirs_come_from_toml(self):
        with tempfile.NamedTemporaryFile("w", suffix=".toml") as t:
            t.write('[field.data_partition]\nartifact_dirs = "build/raw"\nartifact_exts = "raw"\n'); t.flush()
            self.assertEqual(_run(t.name, FILES), ["disk.raw"])


if __name__ == "__main__":
    unittest.main()
