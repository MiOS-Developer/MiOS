#!/usr/bin/env python3
# AI-hint: Tests of mios_cli: a tool answers an exact --help or --version, and every other argument reaches the tool.
# AI-related: usr/libexec/mios/mios_cli.py
import os
import subprocess
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import mios_cli  # noqa: E402
TOOL = '"""What the tool does."""\nimport sys\nsys.path.insert(0, %r)\nimport mios_cli\nmios_cli.standard_flags()\nprint("ran")\n'


class Flags(unittest.TestCase):
    def test_the_checkout_has_a_version(self):
        self.assertNotEqual(mios_cli.version_string(), "unknown")

    def test_only_the_exact_flags_are_answered(self):
        with tempfile.TemporaryDirectory() as tmp:
            tool, version = os.path.join(tmp, "mios-x"), os.path.join(tmp, "VERSION")
            for path, text in ((tool, TOOL % HERE), (version, "9.8.7\nrest\n")):
                with open(path, "w", encoding="utf-8") as out:
                    out.write(text)
            env = {**os.environ, "MIOS_VERSION_FILE": version}
            for args, want in ((["--version"], "mios-x 9.8.7\n"),
                               (["--help"], "usage: mios-x [--help] [--version] [args...]\n\nWhat the tool does.\n"),
                               (["--versions"], "ran\n"), (["--", "--help"], "ran\n"), ([], "ran\n")):
                with self.subTest(args):
                    done = subprocess.run([sys.executable, tool, *args], env=env, capture_output=True, text=True)
                    self.assertEqual((done.returncode, done.stdout), (0, want), done.stderr)


if __name__ == "__main__":
    unittest.main()
