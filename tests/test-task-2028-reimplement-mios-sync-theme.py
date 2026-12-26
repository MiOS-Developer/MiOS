#!/usr/bin/env python3
"""task_2028: mios-sync-theme is a thin shim over `miosd dotfiles sync --global`, with a [migration] toggle and degrade-open bash fallback."""
import os
import shutil
import subprocess
import tempfile
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SHIM = ROOT / "usr/libexec/mios/mios-sync-theme"
TOML = ROOT / "usr/share/mios/mios.toml"
RS = ROOT / "src/mios-rs/miosd/src/dotfiles"

ENGINE_STUB = """#!/usr/bin/env python3
import os, sys
d = os.environ["MIOS_THEME_OUT_DIR"]
os.makedirs(d, exist_ok=True)
open(os.path.join(d, "theme.json"), "w").write("{}\\n")
open(os.path.join(d, "mios-theme.css"), "w").write(":root{}\\n")
"""


class Harness:
    def __init__(self, test, miosd_rc=None):
        self.tmp = Path(tempfile.mkdtemp(prefix="mios-t2028-"))
        test.addCleanup(shutil.rmtree, self.tmp, True)
        self.libexec = self.tmp / "libexec"
        self.libexec.mkdir()
        shutil.copy(SHIM, self.libexec / "mios-sync-theme")
        (self.libexec / "mios-dotfiles-render").write_text(ENGINE_STUB)
        self.bin = self.tmp / "bin"
        self.bin.mkdir()
        self.log = self.tmp / "miosd.log"
        if miosd_rc is not None:
            m = self.bin / "miosd"
            m.write_text(f'#!/bin/sh\necho "$@" >> "{self.log}"\nexit {miosd_rc}\n')
            m.chmod(0o755)

    def run(self, *args, native=None):
        env = {
            "PATH": f"{self.bin}:/usr/bin:/bin",
            "HOME": str(self.tmp / "home"),
            "MIOS_THEME_OUT_DIR": str(self.tmp / "out"),
            "MIOS_VENDOR_TOML": str(TOML),
            "MIOS_HOST_TOML": str(self.tmp / "none.toml"),
            "MIOS_USER_TOML": str(self.tmp / "none2.toml"),
        }
        if native is not None:
            env["MIOS_NATIVE_SYNC_THEME"] = native
        r = subprocess.run(["bash", str(self.libexec / "mios-sync-theme"), *args],
                           env=env, capture_output=True, text=True, timeout=60)
        calls = self.log.read_text().splitlines() if self.log.exists() else []
        return r, calls, self.tmp / "out"


class SyncThemeShim(unittest.TestCase):
    def test_toggle_declared_on(self):
        mig = tomllib.loads(TOML.read_text(encoding="utf-8"))["migration"]
        self.assertIs(mig["use_native_sync_theme"], True)

    def test_noarg_execs_miosd(self):
        r, calls, _ = Harness(self, 0).run()
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(calls, ["dotfiles sync --global"])

    def test_flags_forwarded_unknown_dropped(self):
        r, calls, _ = Harness(self, 0).run("--check", "--apply-home", "--bogus")
        self.assertEqual(calls, ["dotfiles sync --global --check --apply-home"])

    def test_miosd_failure_passes_through(self):
        h = Harness(self, 1)
        r, calls, out = h.run()
        self.assertEqual(r.returncode, 1)
        self.assertEqual(len(calls), 1)
        self.assertFalse((out / "theme.json").exists(), "a real miosd failure must not re-run the bash path")

    def test_degrade_open_without_miosd(self):
        r, calls, out = Harness(self).run("--bridge-only")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(calls, [])
        self.assertTrue((out / "theme.json").is_file())

    def test_degrade_open_when_miosd_predates_subcommand(self):
        r, calls, out = Harness(self, 2).run("--bridge-only")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(len(calls), 1)
        self.assertTrue((out / "mios-theme.css").is_file())

    def test_degrade_open_when_miosd_cannot_be_run(self):
        """126 is what the shell reports for a miosd that is present but refused (no exec bit, exec policy)."""
        for rc in (126, 127):
            with self.subTest(rc=rc):
                r, calls, out = Harness(self, rc).run("--bridge-only")
                self.assertEqual(r.returncode, 0, r.stderr)
                self.assertEqual(len(calls), 1)
                self.assertTrue((out / "theme.json").is_file())
                self.assertIn(f"miosd unavailable (rc={rc})", r.stderr)

    def test_toggle_off_uses_bash_path(self):
        r, calls, out = Harness(self, 0).run("--bridge-only", native="false")
        self.assertEqual(calls, [])
        self.assertTrue((out / "theme.json").is_file())


class RustPort(unittest.TestCase):
    def test_module_registered_and_dispatched(self):
        self.assertTrue((RS / "sync_theme.rs").is_file())
        self.assertIn("pub mod sync_theme;", (RS / "mod.rs").read_text())
        self.assertIn("sync_theme::selects", (RS / "cmd.rs").read_text())

    def test_check_scratch_directory_is_created_not_adopted(self):
        """The bash path used `mktemp -d`; a fixed name under the shared temp dir can be planted."""
        src = (RS / "sync_theme.rs").read_text()
        self.assertIn("fn scratch_dir()", src)
        self.assertNotIn("create_dir_all(", src)

    def test_native_module_does_not_call_the_shim(self):
        src = (RS / "sync_theme.rs").read_text()
        self.assertNotIn('"mios-sync-theme")', src)  # no loop back into the shim
        self.assertIn("mios-generate-icons", src)


if __name__ == "__main__":
    unittest.main()
