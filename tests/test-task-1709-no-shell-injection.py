#!/usr/bin/env python3
"""Task 1709: mios-models and mios-v2v-import never pass values through a shell."""
import os, pathlib, shutil, stat, subprocess, tempfile, tomllib, unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
MIOSD = ROOT / "tools/lib/miosd.sh"
BUILD_ENV = ("MIOS_MIOSD_BIN", "MIOS_NATIVE_BIN_DIR")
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


class ModelsPath(unittest.TestCase):
    def setUp(self):
        self.tmp = pathlib.Path(tempfile.mkdtemp(prefix="t1709m-"))
        self.addCleanup(shutil.rmtree, self.tmp)
        self.marker = self.tmp / "PWNED"
        self.user = self.tmp / "user.toml"
        vendor = self.tmp / "vendor.toml"
        vendor.write_text("[ai]\n")
        self.env = {k: v for k, v in os.environ.items() if not k.startswith("MIOS_") or k in BUILD_ENV}
        self.env.update(MIOS_VENDOR_TOML=str(vendor), MIOS_HOST_TOML=str(self.tmp / "no-host.toml"),
                        MIOS_USER_TOML=str(self.user), MIOS_VENDOR_TOML_D=str(self.tmp / "no-vendor.d"),
                        MIOS_HOST_TOML_D=str(self.tmp / "no-host.d"), MIOS_USER_TOML_D=str(self.tmp / "no-user.d"))

    def models(self, *args):
        r = subprocess.run([str(MIOSD), "mios-models", *args], env=self.env, capture_output=True, text=True)
        if r.returncode == 127:
            self.skipTest(r.stderr.strip())
        return r

    def test_hostile_names_rejected(self):
        for evil in (f"x; touch {self.marker}", f"$(touch {self.marker})", "../etc/passwd", "a/b", "-x", ".."):
            for args in (("add", evil, "http://h/x"), ("rm", evil)):
                r = self.models(*args)
                self.assertEqual(r.returncode, 2, (args, r.stdout, r.stderr))
                self.assertIn("Invalid model name", r.stdout)
        self.assertFalse(self.marker.exists())
        self.assertFalse(self.user.exists())

    def test_hostile_source_cannot_break_toml(self):
        self.assertEqual(self.models("add", "ok.gguf", 'http://h/"\nname="evil').returncode, 2)
        self.assertFalse(self.user.exists())
        source = f"http://h/$(touch {self.marker})"
        r = self.models("add", "ok.gguf", source)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertEqual(tomllib.loads(self.user.read_text())["ai"]["firstboot_models"],
                         [{"name": "ok.gguf", "source": source}])
        self.assertFalse(self.marker.exists())


if __name__ == "__main__":
    unittest.main()
