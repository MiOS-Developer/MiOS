#!/usr/bin/env python3
"""task_3575: the hand-rolled unsigned UKI path (mios-ukify-stage, 10-uki-promote.sh) is gone."""
import os, subprocess, tempfile, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
GONE = [
    "usr/libexec/mios/mios-ukify-stage",
    "usr/lib/greenboot/check/required.d/10-uki-promote.sh",
    "etc/greenboot/check/required.d/10-uki-promote.sh",
]
PATHS = ["usr/lib", "usr/libexec", "etc", "automation", "Containerfile", "usr/share/mios/mios.toml"]


def refs(cwd, paths):
    out = subprocess.run(["git", "grep", "-l", "-e", "mios-ukify-stage", "-e", "10-uki-promote", "--"] + paths,
                         cwd=cwd, capture_output=True, text=True)
    return [l for l in out.stdout.splitlines() if l]


class Deleted(unittest.TestCase):
    def test_files_absent(self):
        for rel in GONE:
            self.assertFalse(os.path.exists(os.path.join(ROOT, rel)), rel)

    def test_no_references(self):
        self.assertEqual(refs(ROOT, PATHS), [])

    def test_negative_control_detector_flags_presence(self):
        with tempfile.TemporaryDirectory() as d:
            subprocess.run(["git", "init", "-q", d], check=True)
            os.makedirs(os.path.join(d, "usr/lib"))
            with open(os.path.join(d, "usr/lib/x"), "w") as f:
                f.write("mios-ukify-stage\n")
            subprocess.run(["git", "-C", d, "add", "-A"], check=True)
            self.assertEqual(refs(d, ["usr/lib"]), ["usr/lib/x"])


if __name__ == "__main__":
    unittest.main()
