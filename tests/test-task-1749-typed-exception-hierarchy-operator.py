#!/usr/bin/env python3
# AI-hint: task_1749: typed MiosConfigError with byte spans; optional sections degrade open.
"""task_1749: typed MiosConfigError with byte spans; optional sections degrade open."""
import os, sys, unittest
from unittest import mock

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path[:0] = [os.path.join(ROOT, "usr/lib/mios/agent-pipe"), os.path.join(ROOT, "usr/lib/mios")]

from mios_pipe.errors import (MiosConfigError, MiosVerbError, MiosDispatchError,
                              MiosError, locate_key)
from mios_pipe.kernel import config as C

SRC = '[colors]\nnote = "é✓"\nbg = "#36345"\n'


class T(unittest.TestCase):
    def test_tree(self):
        for c in (MiosConfigError, MiosVerbError, MiosDispatchError):
            self.assertTrue(issubclass(c, MiosError))

    def test_byte_span(self):
        b0, b1 = locate_key(SRC, "colors", "bg")
        self.assertEqual(SRC.encode()[b0:b1], b'"#36345"')
        self.assertNotEqual(SRC.index('"#36345"'), b0)  # bytes, not chars
        self.assertIsNone(locate_key(SRC, "colors", "missing"))
        self.assertIsNone(locate_key(SRC, "ports", "bg"))

    def test_bad_color_raises_spanned(self):
        with mock.patch("mios_db_config.section", return_value={"bg": "#36345"}):
            pass
        with self.assertRaises(MiosConfigError) as cm:
            C._validate_colors({"bg": "#36345"}, SRC, "mios.toml")
        e = cm.exception
        self.assertEqual((e.section, e.key), ("colors", "bg"))
        self.assertIsNotNone(e.span)
        self.assertIn("^^^^^^^^", e.render())
        self.assertIn("help:", e.render())

    def test_toml_section_wiring(self):
        with mock.patch("mios_db_config.section", return_value={"bg": "red"}):
            with self.assertRaises(MiosConfigError):
                C._toml_section("colors")
        with mock.patch("mios_db_config.section", return_value={"bg": "#363450"}):
            self.assertEqual(C._toml_section("colors"), {"bg": "#363450"})

    def test_optional_section_degrades_open(self):
        with mock.patch("mios_db_config.section", return_value=None):
            self.assertEqual(C._toml_section("nonesuch"), {})
        with mock.patch("mios_db_config.section", side_effect=RuntimeError("x")):
            self.assertEqual(C._toml_section("colors"), {})

    def test_cfg_num(self):
        with mock.patch.dict(os.environ, {}, clear=False):
            os.environ.pop("T1749", None)
            with self.assertRaises(MiosConfigError) as cm:
                C._cfg_num({"mcp": "abc"}, "T1749", "mcp", None, section="ports")
            self.assertEqual((cm.exception.section, cm.exception.key), ("ports", "mcp"))
            self.assertEqual(C._cfg_num({"mcp": "abc"}, "T1749", "mcp", 7), 7)  # legacy
            self.assertEqual(C._cfg_num({}, "T1749", "mcp", 7, section="ports"), 7)
            self.assertEqual(C._cfg_num({"mcp": 0}, "T1749", "mcp", 7, section="ports"), 0)


if __name__ == "__main__":
    unittest.main()
