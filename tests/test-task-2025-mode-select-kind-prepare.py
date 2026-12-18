#!/usr/bin/env python3
"""task_2025: mode-select kind for prepare-root.conf; render half of 77 demoted to the engine."""
import os
import re
import subprocess
import tempfile
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
ENGINE = ROOT / "usr/libexec/mios/mios-dotfiles-render"
SCRIPT_PATH = ROOT / "automation/77-composefs-verity.sh"
SCRIPT = SCRIPT_PATH.read_text()
REGISTRY = (ROOT / "src/mios-rs/miosd/src/dotfiles/registry.rs").read_text()
TOML_PATH = ROOT / "usr/share/mios/mios.toml"
CONF = (ROOT / "usr/lib/ostree/prepare-root.conf").read_text()


def surface():
    with open(TOML_PATH, "rb") as fh:
        data = tomllib.load(fh)
    return data.get("dotfiles", {}).get("registry", {}).get("prepare-root", {})


def scratch_env(tmp, mode):
    """Env that can only touch `tmp`: SSOT copy with the requested mode, scratch conf."""
    toml = Path(tmp) / "mios.toml"
    text = TOML_PATH.read_text()
    toml.write_text(re.sub(r'(?m)^composefs_mode = .*$', f'composefs_mode = "{mode}"', text))
    env = {k: v for k, v in os.environ.items() if not k.startswith("MIOS_")}
    env.update(MIOS_TOML=str(toml), MIOS_TOML_ROOT=str(ROOT), COMPOSEFS_CONF=str(Path(tmp) / "conf"),
               MIOS_COMPOSEFS_NATIVE="false")  # test the bash render path, not the native miosd shim
    return env


def run_77(tmp, mode):
    env = scratch_env(tmp, mode)
    # Refuse to ever act on the real system root.
    assert env["COMPOSEFS_CONF"].startswith(str(tmp))
    return subprocess.run(["bash", str(SCRIPT_PATH)], env=env, capture_output=True, text=True, cwd=tmp)


class ModeSelect(unittest.TestCase):
    def test_engines_know_kind(self):
        self.assertIn('"mode-select"', REGISTRY)
        self.assertIn("ModeSelect", REGISTRY)
        self.assertIn('"mode-select"', ENGINE.read_text())

    def test_surface_registered(self):
        s = surface()
        self.assertEqual(s.get("kind"), "mode-select")
        self.assertEqual(s.get("target"), "usr/lib/ostree/prepare-root.conf")
        self.assertEqual(s.get("mode_key"), "security.composefs_mode")
        self.assertEqual(set(s.get("modes", {})), {"verity", "yes"})  # off = skip, no body

    def test_templates_byte_match_committed_conf(self):
        modes = surface().get("modes", {})
        self.assertEqual(modes.get("verity"), CONF)
        self.assertEqual(modes.get("yes"), CONF.replace("enabled = verity", "enabled = yes"))

    def test_script_delegates_render_and_keeps_runtime_effects(self):
        self.assertRegex(SCRIPT, r'render prepare-root')
        self.assertIsNone(re.search(r"cat > \"\$conf\" <<", SCRIPT), "heredoc render must be gone")
        self.assertIn('cp -a "$conf" "${conf}.orig"', SCRIPT)
        self.assertIn('ln -sf /dev/null "$etc_systemd/systemd-remount-fs.service"', SCRIPT)

    def test_script_renders_both_modes_and_off_skips(self):
        for mode, want in (("verity", CONF), ("yes", CONF.replace("enabled = verity", "enabled = yes"))):
            with tempfile.TemporaryDirectory(dir="/var/tmp") as tmp:
                (Path(tmp) / "conf").write_text("old\n")
                r = run_77(tmp, mode)
                self.assertEqual(r.returncode, 0, r.stderr)
                self.assertEqual((Path(tmp) / "conf").read_text(), want)
                self.assertEqual((Path(tmp) / "conf.orig").read_text(), "old\n")  # .orig stays in bash
        with tempfile.TemporaryDirectory(dir="/var/tmp") as tmp:
            r = run_77(tmp, "off")
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertFalse((Path(tmp) / "conf").exists())

    def test_engine_off_projects_nothing_and_bad_surface_is_fatal(self):
        with tempfile.TemporaryDirectory(dir="/var/tmp") as tmp:
            env = scratch_env(tmp, "off")
            out = Path(tmp) / "o"
            r = subprocess.run([str(ENGINE), "render", "prepare-root", "--out", str(out)],
                               env=env, capture_output=True, text=True)
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertFalse(out.exists())
            # negative: a mode-select surface without mode_key/modes is rejected (exit 3)
            bad = Path(tmp) / "bad.toml"
            bad.write_text(TOML_PATH.read_text().replace('mode_key = "security.composefs_mode"\n', "", 1))
            env["MIOS_TOML"] = str(bad)
            r = subprocess.run([str(ENGINE), "check"], env=env, capture_output=True, text=True)
            self.assertEqual(r.returncode, 3)
            self.assertIn("mode-select", r.stderr)

    def test_engine_check_green_for_committed_conf(self):
        with tempfile.TemporaryDirectory(dir="/var/tmp") as tmp:
            r = subprocess.run([str(ENGINE), "check", "prepare-root"], env=scratch_env(tmp, "verity"),
                               capture_output=True, text=True)
            self.assertEqual(r.returncode, 0, r.stderr)


if __name__ == "__main__":
    unittest.main()
