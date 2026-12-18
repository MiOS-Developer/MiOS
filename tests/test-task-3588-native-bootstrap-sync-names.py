#!/usr/bin/env python3
"""task_3588: native `mios-gen bootstrap-sync --check` names the file and each drifted dotted key.

Set MIOS_GEN_BIN to a prebuilt binary built from this tree, or the test builds it
(musl target; CARGO_TARGET_DIR defaults to a scratch directory).
"""
import os, shutil, subprocess, tempfile, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CRATE = ROOT / "tools/native/mios-gen"
TOOLCHAIN = "/usr/lib/mios/rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin"

AUTH = """[bootstrap.sync]
mirror_files = ["VERSION"]
not_mirrored = ["mios.toml"]
mirror_toml_tables = ["ports"]
mirror_toml_keys = ["theme.padding"]
[ports]
searxng = 8888
hermes = 8642
[theme]
padding = [1]
"""


def binary():
    env = os.environ.get("MIOS_GEN_BIN")
    if env:
        return env
    target = os.environ.get("CARGO_TARGET_DIR") or tempfile.gettempdir() + "/mios-3588-target"
    e = dict(os.environ, CARGO_TARGET_DIR=target, CARGO_BUILD_JOBS="4",
             PATH=TOOLCHAIN + os.pathsep + os.environ["PATH"])
    subprocess.run(["cargo", "build", "--offline"], cwd=CRATE, env=e, check=True,
                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    for p in Path(target).glob("*/debug/mios-gen"):
        return str(p)
    return str(Path(target) / "debug/mios-gen")


class BootstrapSyncNames(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.bin = binary()

    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp, True)
        (self.tmp / "src/usr/share/mios").mkdir(parents=True)
        (self.tmp / "src/usr/share/mios/mios.toml").write_text(AUTH)
        (self.tmp / "src/VERSION").write_text("1\n")
        src = str(self.tmp / "src")
        (self.tmp / "boot").mkdir()
        (self.tmp / "boot/VERSION").write_text("1\n")
        self.boot_toml = self.tmp / "boot/mios.toml"
        self.boot_toml.write_text("[ports]\nsearxng = 8888\nhermes = 8642\n[theme]\npadding = [1]\n")
        for d in (src, str(self.tmp / "boot")):  # scratch repos under the temp dir only
            for c in (["init", "-q"], ["add", "-A"]):
                subprocess.run(["git", "-C", d] + c, check=True, capture_output=True)

    def check(self):
        return subprocess.run([self.bin, "bootstrap-sync", "--check", "--root", str(self.tmp / "src"),
                               "--bootstrap", str(self.tmp / "boot")], capture_output=True, text=True)

    def test_in_sync_passes(self):
        r = self.check()
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_table_scalar_drift_names_file_and_key(self):
        self.boot_toml.write_text(self.boot_toml.read_text().replace("searxng = 8888", "searxng = 1"))
        r = self.check()
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("mios.toml: ports.searxng", r.stderr)
        self.assertNotIn("ports.hermes", r.stderr)

    def test_extra_and_mirrored_key_drift_named(self):
        self.boot_toml.write_text("[ports]\nsearxng = 8888\nhermes = 8642\nstale = 1\n[theme]\npadding = [2]\n")
        r = self.check()
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("mios.toml: ports.stale", r.stderr)
        self.assertIn("mios.toml: theme.padding", r.stderr)


if __name__ == "__main__":
    unittest.main()
