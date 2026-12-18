#!/usr/bin/env python3
"""task_241: the MiOS-Data manifest stamps a content digest per offline mirror, so a deployed
host can tell whether its store is current. Reuses the stage harness of test-usb-format.py."""
import importlib.util
import json
import os
import unittest

_ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
_spec = importlib.util.spec_from_file_location("usbfmt", os.path.join(_ROOT, "tests", "test-usb-format.py"))
usbfmt = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(usbfmt)
Base = usbfmt.TestFieldOfflineMirrors


class TestMirrorDigest(unittest.TestCase):
    setUp = Base.setUp
    tool = Base.tool
    stage = Base.stage
    recording_stubs = Base.recording_stubs
    manifest = Base.manifest

    def run_stage(self):
        self.recording_stubs()
        r = self.stage("--archive", self.archive)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        return self.manifest()["mirrors"]

    def test_ok_mirrors_carry_a_digest_that_tracks_content(self):
        m = self.run_stage()
        for name in ("dnf", "pip"):
            self.assertEqual(m[name]["status"], "ok")
            self.assertRegex(m[name]["digest"], r"^[0-9a-f]{64}$")
        first = m["pip"]["digest"]
        # A new wheel on the stick changes the digest on the next stamp.
        pipdir = os.path.join(self.stick, "MiOS-Data", m["pip"]["path"].split("/", 1)[1])
        open(os.path.join(pipdir, "extra-2-py3-none-any.whl"), "w").close()
        self.assertEqual(self.stage("--archive", self.archive).returncode, 0)
        self.assertNotEqual(self.manifest()["mirrors"]["pip"]["digest"], first)

    def test_skipped_mirrors_have_an_empty_digest(self):
        self.tool("podman", "exit 1\n")
        r = self.stage("--archive", self.archive)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        for name, entry in self.manifest()["mirrors"].items():
            self.assertEqual(entry["status"], "skipped", name)
            self.assertEqual(entry["digest"], "", name)

del Base  # keep the borrowed harness class out of this file's test discovery


if __name__ == "__main__":
    unittest.main()
