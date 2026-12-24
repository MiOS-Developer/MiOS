#!/usr/bin/env python3
# AI-hint: Checks that the window-snap region command prints a rectangle and reports bad input by exit code
# AI-related: usr/libexec/mios/mios_window_region.py, usr/libexec/mios/mios-window
"""Command-line tests for mios_window_region.py; its geometry is tested in the Rust module."""
import os
import subprocess
import unittest

_MIOSD = os.path.join(os.path.dirname(os.path.abspath(__file__)), "../../../tools/lib/miosd.sh")

class CliTests(unittest.TestCase):
    def _run(self, args, stdin_text):
        done = subprocess.run([_MIOSD, "mios_window_region.py", *args], input=stdin_text,
                              capture_output=True, text=True)
        if done.returncode == 127:
            self.skipTest("no miosd: cd src/mios-rs && cargo build -p miosd")
        return done.returncode, done.stdout

    def test_cli_prints_absolute_rect(self):
        layout = '{"screens":[{"work":{"x":0,"y":0,"width":1920,"height":1080}}]}'
        code, out = self._run(["right-half"], layout)
        self.assertEqual(code, 0)
        self.assertEqual(out.strip(), "960 0 960 1080")

    def test_cli_unknown_region_exit_2(self):
        layout = '{"screens":[{"work":{"x":0,"y":0,"width":1920,"height":1080}}]}'
        code, _ = self._run(["sideways"], layout)
        self.assertEqual(code, 2)

    def test_cli_bad_json_exit_3(self):
        code, _ = self._run(["left-half"], "not json")
        self.assertEqual(code, 3)

if __name__ == "__main__":
    unittest.main(verbosity=2)
