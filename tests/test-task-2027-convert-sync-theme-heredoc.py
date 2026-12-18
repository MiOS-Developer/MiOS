#!/usr/bin/env python3
"""task_2027: mios-sync-theme delegates theme.json + mios-theme.css to two registry surfaces of the dotfiles engine."""
import json
import os
import re
import subprocess
import sys
import tempfile
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "usr/libexec/mios/mios-sync-theme"
TOML = ROOT / "usr/share/mios/mios.toml"
SURFACES = {
    "theme-bridge-json": ("usr/share/mios/theme/templates/theme.json.tmpl", "etc/mios/theme/theme.json"),
    "theme-bridge-css": ("usr/share/mios/theme/templates/mios-theme.css.tmpl", "etc/mios/theme/mios-theme.css"),
}
REAL_ROOT = Path("/")


def registry():
    return tomllib.loads(TOML.read_text(encoding="utf-8"))["dotfiles"]["registry"]


def heredoc_present(text):
    return re.search(r"python3\s+-\s*<<-?\s*['\"]?\w+", text) is not None


def scratch_dir_ok(path):
    """A scratch output dir must be a real directory outside the system root's /etc, /usr and /var/lib."""
    p = Path(path).resolve()
    return not any(p == REAL_ROOT / d or (REAL_ROOT / d) in p.parents for d in ("etc", "usr", "var/lib"))


def run_sync(out_dir, *args):
    """Run the worktree's mios-sync-theme into a scratch dir with a stub generator and scratch HOME (never the system root)."""
    assert scratch_dir_ok(out_dir), f"refusing scratch dir {out_dir}"
    stub = Path(out_dir).parent / "mios-gen-stub"
    stub.write_text("#!/bin/sh\necho '[]'\n")
    stub.chmod(0o755)
    env = {k: v for k, v in os.environ.items() if not k.startswith("MIOS_")}
    env.update(HOME=str(Path(out_dir).parent), MIOS_VENDOR_TOML=str(TOML), MIOS_HOST_TOML="/nonexistent.toml",
               MIOS_USER_TOML="/nonexistent.toml", MIOS_GEN=str(stub), MIOS_THEME_OUT_DIR=str(out_dir))
    return subprocess.run(["bash", str(SCRIPT), "--bridge-only", *args], env=env, capture_output=True, text=True, timeout=120)


class SyncThemeHeredocGone(unittest.TestCase):
    def test_no_heredoc_in_script(self):
        self.assertFalse(heredoc_present(SCRIPT.read_text()), "embedded python heredoc still present")

    def test_script_renders_both_surfaces(self):
        text = SCRIPT.read_text()
        self.assertRegex(text, r"render theme-bridge-json theme-bridge-css")
        self.assertIn("MIOS_THEME_OUT_DIR:-/etc/mios/theme", text)
        for needle in ("opacity_pct", "json.dumps", "/ 100"):
            self.assertNotIn(needle, text)

    def test_registry_surfaces_and_templates(self):
        reg = registry()
        for name, (tmpl, target) in SURFACES.items():
            with self.subTest(surface=name):
                self.assertIn(name, reg)
                self.assertEqual((reg[name]["template"], reg[name]["target"]), (tmpl, target))
                self.assertTrue((ROOT / tmpl).is_file(), f"missing template {tmpl}")


class BridgeOutput(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.TemporaryDirectory(dir=os.environ.get("TMPDIR", "/var/tmp"))
        cls.out = Path(cls.tmp.name) / "theme"
        cls.proc = run_sync(cls.out)

    @classmethod
    def tearDownClass(cls):
        cls.tmp.cleanup()

    def test_engine_emits_both_files(self):
        self.assertEqual(self.proc.returncode, 0, self.proc.stderr)
        self.assertTrue((self.out / "theme.json").is_file())
        self.assertTrue((self.out / "mios-theme.css").is_file())
        self.assertEqual((self.out / "theme.json").stat().st_mode & 0o777, 0o644)

    def test_json_shape_and_css_values_agree(self):
        data = json.loads((self.out / "theme.json").read_text())
        css = (self.out / "mios-theme.css").read_text()
        self.assertEqual((self.out / "theme.json").read_text(), json.dumps(data, indent=2, sort_keys=True) + "\n")
        self.assertIn(f"--mios-bg: {data['bg']};", css)
        self.assertIn(f"--mios-opacity: {data['opacity_pct'] / 100};", css)
        self.assertIn(f"--mios-bar: {data['design']['bar_px']}px;", css)
        self.assertIn(f"--mios-radius: {data['radius_px']}px;", css)
        self.assertNotIn("@MIOS:", css)
        self.assertEqual(data["keymap"], [])  # the stub generator

    def test_committed_bridge_matches_output_but_keymap(self):
        committed = json.loads((ROOT / "etc/mios/theme/theme.json").read_text())
        fresh = json.loads((self.out / "theme.json").read_text())
        committed.pop("keymap"), fresh.pop("keymap")
        self.assertEqual(committed, fresh)
        self.assertEqual((ROOT / "etc/mios/theme/mios-theme.css").read_text(), (self.out / "mios-theme.css").read_text())

    def test_check_mode_writes_nothing(self):
        with tempfile.TemporaryDirectory(dir=os.environ.get("TMPDIR", "/var/tmp")) as d:
            out = Path(d) / "theme"
            p = run_sync(out, "--check")
            self.assertEqual(p.returncode, 0, p.stderr)
            self.assertIn("would write", p.stdout)
            self.assertFalse(out.exists())


class Negatives(unittest.TestCase):
    def test_heredoc_detector_sees_heredoc(self):
        self.assertTrue(heredoc_present("python3 - <<'PY'\nprint(1)\nPY\n"))
        self.assertFalse(heredoc_present('python3 "$_engine" render a b\n'))

    def test_scratch_guard_refuses_system_paths(self):
        for bad in ("/etc/mios/theme", "/usr/share/x", "/var/lib/mios"):
            self.assertFalse(scratch_dir_ok(bad))
        self.assertTrue(scratch_dir_ok("/var/tmp/x"))

    def test_unknown_bridge_token_fails(self):
        sys.path.insert(0, str(ROOT / "usr/lib/mios"))
        import mios_theme_bridge
        with self.assertRaises(Exception):
            mios_theme_bridge.token("bridge.nonsense", {})


if __name__ == "__main__":
    unittest.main()
