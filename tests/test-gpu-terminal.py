#!/usr/bin/env python3
# AI-hint: Runs gpu_terminal.py and checks the Alacritty config it renders from the merged mios.toml and its fixture check on both sides.
# AI-related: src/mios-rs/mios-runtime/src/port/gpu_terminal.rs, etc/skel/.config/alacritty/alacritty.toml, tools/lib/miosd.sh
import os
import subprocess
import tempfile
import tomllib
import unittest

_ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
_TOOL = [os.path.join(_ROOT, "tools", "lib", "miosd.sh"), "gpu_terminal.py"]
_VENDOR = os.path.join(_ROOT, "usr", "share", "mios", "mios.toml")
_GOLDEN = "etc/skel/.config/alacritty/alacritty.toml"


class TestGPUTerminal(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix="mios-test-gpu-")
        self.addCleanup(tmp.cleanup)
        self.tmp = tmp.name

    def run_tool(self, *args, **env):
        """The overlay pinned to this tree's vendor tier plus an optional user tier; no host tier."""
        overlay = {"MIOS_VENDOR_TOML": _VENDOR, "MIOS_VENDOR_TOML_D": os.path.join(_ROOT, "usr/lib/mios/mios.d"),
                   "MIOS_HOST_TOML": "/nonexistent/mios.toml", "MIOS_USER_TOML": "/nonexistent/user/mios.toml"}
        done = subprocess.run([*_TOOL, *args], env={**os.environ, **overlay, **env}, cwd=_ROOT,
                              capture_output=True, text=True, timeout=120)
        if done.returncode == 127:
            self.skipTest("no miosd build: cd src/mios-rs && cargo build -p miosd")
        return done

    def write(self, name, text):
        path = os.path.join(self.tmp, name)
        with open(path, "w", encoding="utf-8") as fh:
            fh.write(text)
        return path

    def with_user_tier(self, text):
        return self.run_tool(MIOS_USER_TOML=self.write("user.toml", text))

    def test_alacritty_config_generation(self):
        done = self.run_tool()
        self.assertEqual(done.returncode, 0, done.stderr)
        with open(_VENDOR, "rb") as fh:
            theme = tomllib.load(fh)["theme"]
        self.assertIn(f"opacity = {float(theme.get('opacity', 50)) / 100.0:.2f}", done.stdout)
        self.assertEqual(tomllib.loads(done.stdout)["font"],
                         {"normal": {"family": theme["font"]["family"]}, "size": float(theme["font"]["size"])})

    def test_padding_from_user_tier(self):
        done = self.with_user_tier('[theme]\npadding = "3"\n[theme.edge]\nwm_gaps_outer_px = 7\n')
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertIn("padding = { x = 3, y = 3 }\n", done.stdout)
        window = tomllib.loads(done.stdout)["window"]
        self.assertEqual(window["padding"], {"x": 3, "y": 3})
        self.assertIs(window["dynamic_padding"], False)

    def test_symmetric_two_value_padding(self):
        done = self.with_user_tier('[theme]\npadding = "4, 2"\n')
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(tomllib.loads(done.stdout)["window"]["padding"], {"x": 4, "y": 2})

    def test_asymmetric_padding_rejected(self):
        for raw, reason in (("1, 2, 3, 2", "alacritty: asymmetric [theme].padding"),
                            ("1, 2, 1, 4", "alacritty: asymmetric [theme].padding"),
                            ("-1", "not a non-negative integer")):
            with self.subTest(raw=raw):
                done = self.with_user_tier(f'[theme]\npadding = "{raw}"\n')
                self.assertEqual((done.returncode, done.stdout), (1, ""))
                self.assertIn(reason, done.stderr)

    def test_committed_copy_is_current(self):
        done = self.run_tool("--check-fixture", _ROOT)
        self.assertEqual(done.returncode, 0, done.stderr)

    def test_check_fixture_both_sides(self):
        done = self.run_tool("--write-fixture", self.tmp)
        self.assertEqual(done.returncode, 0, done.stderr)
        done = self.run_tool("--check-fixture", self.tmp)
        self.assertEqual(done.returncode, 0, done.stderr)
        with open(os.path.join(self.tmp, _GOLDEN), encoding="utf-8") as fh:
            text = fh.read()
        self.write(_GOLDEN, text.replace("dynamic_padding = false", "dynamic_padding = true"))
        done = self.run_tool("--check-fixture", self.tmp)
        self.assertEqual(done.returncode, 1)
        self.assertIn("alacritty.toml:6: committed 'dynamic_padding = true'", done.stderr)
        vendor = self.write("vendor.toml", '[theme]\npadding = "1, 2, 3, 4"\nscrollbar_state = "hidden"\n')
        done = self.run_tool("--check-fixture", _ROOT, MIOS_VENDOR_TOML=vendor)
        self.assertEqual(done.returncode, 1)
        self.assertIn("alacritty: asymmetric [theme].padding '1, 2, 3, 4'", done.stderr)


if __name__ == "__main__":
    unittest.main()
