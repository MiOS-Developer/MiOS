#!/usr/bin/env python3
# AI-hint: Automated unit test suite for dynamic plugin loader and subcommand discovery (task_458).
# AI-doc: usr/share/doc/mios/manual/mios.md
from __future__ import annotations

import json
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

_HERE = os.path.dirname(os.path.abspath(__file__))
_ROOT = os.path.normpath(os.path.join(_HERE, ".."))
MIOS = [os.path.join(_ROOT, "tools", "lib", "native.sh"), "mios-agent-relay", "run", "mios"]
_CLI_LIB = os.path.join(_ROOT, "usr", "lib", "mios")

if _CLI_LIB not in sys.path:
    sys.path.insert(0, _CLI_LIB)


DEMO = '''#!/usr/bin/env python3
# AI-hint: Sample dynamic plugin demonstrating plugin loader discovery and execution.
import json
import sys

if "--json" in sys.argv:
    print(json.dumps({"plugin": "plugin-demo", "status": "active", "args": sys.argv[1:]}))
'''


class TestPluginLoader(unittest.TestCase):
    """Validates dynamic plugin discovery and execution."""

    def setUp(self):
        self.env = os.environ.copy()
        # The shipped demo is a link to miosd, which a checkout does not hold; this root has a script.
        held = tempfile.TemporaryDirectory(prefix="mios-plugins-")
        self.addCleanup(held.cleanup)
        self.env["MIOS_ROOT"] = held.name
        self.plugins = pathlib.Path(held.name, "usr/libexec/mios/plugins")
        self.plugins.mkdir(parents=True)
        (self.plugins / "plugin-demo.py").write_text(DEMO)

    def test_plugin_loader_import_and_discovery(self):
        from cli.plugin_loader import PluginLoader
        with mock.patch.dict(os.environ, {"MIOS_DRIFT_ROOT": "", "MIOS_ROOT": self.env["MIOS_ROOT"]}):
            loader = PluginLoader()
        plugins = loader.discover_plugins()
        info = plugins["plugin-demo"]
        self.assertEqual(info.name, "plugin-demo")
        self.assertTrue(info.is_python)
        self.assertIn("Sample dynamic plugin", info.description)

    def test_a_greeting_reaches_the_assistant(self):
        # `mios <prompt>` is the chat; a shipped plugin with a conversational name would answer instead.
        shipped = {name.removesuffix(".py").removeprefix("mios-")
                   for name in os.listdir(os.path.join(_ROOT, "usr", "libexec", "mios", "plugins"))}
        self.assertIn("plugin-demo", shipped)
        self.assertFalse({"hello", "hi", "hey", "help", "what", "who", "how"} & shipped, sorted(shipped))

    def test_cli_plugin_help_output(self):
        res = subprocess.run([*MIOS, "--help"], env=self.env, capture_output=True, text=True)
        self.assertEqual(res.returncode, 0)
        self.assertIn("Plugins:", res.stderr)
        self.assertIn("mios plugin-demo", res.stderr)

    def test_cli_plugin_execution_json(self):
        res = subprocess.run([*MIOS, "plugin-demo", "--json"], env=self.env, capture_output=True, text=True)
        self.assertEqual(res.returncode, 0, f"Error: {res.stderr}")
        data = json.loads(res.stdout)
        self.assertEqual(data.get("plugin"), "plugin-demo")
        self.assertEqual(data.get("status"), "active")

    def test_cli_plugin_may_be_a_link_to_a_compiled_program(self):
        # The shipped plugins are such links: the program must start itself, not be read by Python.
        (self.plugins / "plugin-native.py").symlink_to(shutil.which("printf"))
        res = subprocess.run([*MIOS, "plugin-native", "%s %s", "a", "b"], env=self.env, capture_output=True, text=True)
        self.assertEqual((res.returncode, res.stdout), (0, "a b"), f"Error: {res.stderr}")

    def test_cli_unknown_plugin_fails(self):
        from cli.plugin_loader import PluginLoader
        loader = PluginLoader()
        rc = loader.execute_plugin("non_existent_subcommand_xyz", [])
        self.assertEqual(rc, 127)


def main() -> int:
    suite = unittest.TestLoader().loadTestsFromTestCase(TestPluginLoader)
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    return 0 if result.wasSuccessful() else 1


if __name__ == "__main__":
    sys.exit(main())
