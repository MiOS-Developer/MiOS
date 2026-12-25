#!/usr/bin/env python3
"""Task 1709: mios-v2v-import never passes values through a shell."""
import os, pathlib, shutil, stat, subprocess, tempfile, unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
V2V = ROOT / "usr/libexec/mios/mios-v2v-import"


class StaticChecks(unittest.TestCase):
    def test_no_shell_constructs(self):
        text = V2V.read_text()
        self.assertNotRegex(text, r"os\.system\s*\(")
        self.assertNotRegex(text, r"shell\s*=\s*True")
        self.assertNotRegex(text, r"os\.popen\s*\(")


class V2VLive(unittest.TestCase):
    def setUp(self):
        self.tmp = pathlib.Path(tempfile.mkdtemp(prefix="t1709-"))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.marker = self.tmp / "PWNED"
        self.argv_log = self.tmp / "argv.log"
        bindir = self.tmp / "bin"
        bindir.mkdir()
        stub = bindir / "virt-v2v"
        stub.write_text('#!/bin/sh\nfor a in "$@"; do printf "%%s\\n" "$a" >> "%s"; done\n' % (self.argv_log,))
        stub.chmod(stub.stat().st_mode | stat.S_IXUSR)
        toml = self.tmp / "m.toml"
        toml.write_text("[virt.v2v]\nenabled = true\n")
        self.env = dict(os.environ, PATH=f"{bindir}:{os.environ['PATH']}", MIOS_TOML=str(toml))

    def run_v2v(self, *args):
        return subprocess.run(["bash", str(V2V), *args], env=self.env, capture_output=True, text=True)

    def test_hostile_input_path_is_one_literal_argv(self):
        for evil in (f"/x/a.ova; touch {self.marker}", f"/x/$(touch {self.marker}).ova"):
            self.argv_log.unlink(missing_ok=True)
            r = self.run_v2v("guest1", evil)
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertEqual(self.argv_log.read_text().splitlines()[-1], evil)
            self.assertFalse(self.marker.exists())

    def test_hostile_guest_name_rejected(self):
        for evil in (f"g; touch {self.marker}", f"g$(touch {self.marker})", "-oops"):
            r = self.run_v2v(evil, "/x/a.ova")
            self.assertEqual(r.returncode, 2)
            self.assertFalse(self.argv_log.exists())
            self.assertFalse(self.marker.exists())

    def test_option_like_input_path_rejected(self):
        self.assertEqual(self.run_v2v("guest1", "--evil").returncode, 2)
        self.assertFalse(self.argv_log.exists())

    def test_valid_name_runs(self):
        r = self.run_v2v("guest-1.x", "/x/a.ova")
        self.assertEqual(r.returncode, 0)
        self.assertIn("guest-1.x", self.argv_log.read_text().splitlines())


if __name__ == "__main__":
    unittest.main()
