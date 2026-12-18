#!/usr/bin/env python3
"""Task 1709: mios-models and mios-v2v-import never pass values through a shell."""
from unittest import mock
import importlib.machinery, importlib.util, os, pathlib, re, stat, subprocess, sys, tempfile, unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "usr/libexec/mios"))  # mios_cli sits beside the tool
MODELS = ROOT / "usr/libexec/mios/mios-models"
V2V = ROOT / "usr/libexec/mios/mios-v2v-import"


def load_models():
    loader = importlib.machinery.SourceFileLoader("mios_models_t1709", str(MODELS))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


class StaticChecks(unittest.TestCase):
    def test_no_shell_constructs(self):
        for f in (MODELS, V2V):
            text = f.read_text()
            self.assertNotRegex(text, r"os\.system\s*\(", f.name)
            self.assertNotRegex(text, r"shell\s*=\s*True", f.name)
            self.assertNotRegex(text, r"os\.popen\s*\(", f.name)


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
        self.marker = self.tmp / "PWNED"
        os.environ["MIOS_USER_TOML"] = str(self.tmp / "user.toml")
        self.m = load_models()
        self.m.MODELS_DIR = self.tmp / "models"
        self.m.MODELS_DIR.mkdir()

    def test_sync_uses_argv_list_without_shell(self):
        calls = []
        class R: returncode = 0
        def fake(*a, **k):
            calls.append((a, k)); return R()
        # Redirect the sentinel/firstboot paths into the temp dir so the real
        # /var/lib/mios state is never touched.
        tmp = self.tmp
        class FakePathlib:
            Path = staticmethod(lambda p: pathlib.Path(tmp) / pathlib.Path(str(p)).name)
        self.m.pathlib = FakePathlib
        # Patch through a scoped shim so the global subprocess/os modules are
        # restored afterwards (other tests rely on the real ones).
        class FakeSub:
            run = staticmethod(fake)
        self.m.subprocess = FakeSub
        with mock.patch.object(os, "system", lambda *_: self.fail("os.system used")):
            self.assertEqual(self.m.do_sync(), 0)
        (args, kw), = calls
        self.assertIsInstance(args[0], list)
        self.assertFalse(kw.get("shell"))

    def test_hostile_names_rejected(self):
        for evil in (f"x; touch {self.marker}", f"$(touch {self.marker})", "../etc/passwd", "a/b", "-x", ".."):
            self.assertEqual(self.m.do_add(evil, "http://h/x"), 2, evil)
            self.assertEqual(self.m.do_rm(evil), 2, evil)
        self.assertFalse(self.marker.exists())
        self.assertFalse((self.tmp / "user.toml").exists())

    def test_hostile_source_cannot_break_toml(self):
        self.assertEqual(self.m.do_add("ok.gguf", 'http://h/"\nname="evil'), 2)
        self.assertEqual(self.m.do_add("ok.gguf", f"http://h/$(touch {self.marker})"), 0)
        self.assertIn("$(touch", (self.tmp / "user.toml").read_text())
        self.assertFalse(self.marker.exists())


if __name__ == "__main__":
    unittest.main()
