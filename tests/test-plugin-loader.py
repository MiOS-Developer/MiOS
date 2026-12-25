#!/usr/bin/env python3
# AI-hint: Tests of the Python plugin loader. The mios command's own plugins are tested in Rust.
# AI-doc: usr/share/doc/mios/manual/mios.md
from __future__ import annotations

import os
import pathlib
import sys
import tempfile
import unittest
from unittest import mock

_HERE = os.path.dirname(os.path.abspath(__file__))
_ROOT = os.path.normpath(os.path.join(_HERE, ".."))
_CLI_LIB = os.path.join(_ROOT, "usr", "lib", "mios")

if _CLI_LIB not in sys.path:
    sys.path.insert(0, _CLI_LIB)


DEMO = '# AI-hint: Sample dynamic plugin.\n'


class TestPluginLoader(unittest.TestCase):
    """Validates dynamic plugin discovery and execution."""

    def setUp(self):
        held = tempfile.TemporaryDirectory(prefix="mios-plugins-")
        self.addCleanup(held.cleanup)
        self.root = held.name
        plugins = pathlib.Path(held.name, "usr/libexec/mios/plugins")
        plugins.mkdir(parents=True)
        (plugins / "plugin-demo.py").write_text(DEMO)

    def test_plugin_loader_import_and_discovery(self):
        from cli.plugin_loader import PluginLoader
        with mock.patch.dict(os.environ, {"MIOS_DRIFT_ROOT": "", "MIOS_ROOT": self.root}):
            loader = PluginLoader()
        plugins = loader.discover_plugins()
        info = plugins["plugin-demo"]
        self.assertEqual(info.name, "plugin-demo")
        self.assertTrue(info.is_python)
        self.assertIn("Sample dynamic plugin", info.description)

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
