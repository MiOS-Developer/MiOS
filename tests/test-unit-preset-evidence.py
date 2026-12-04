#!/usr/bin/env python3
"""Preset checkpoint controls using only extracted definitions and synthetic collaborators."""
import ast
import pathlib
from pathlib import Path
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock

ROOT = Path(__file__).resolve().parents[1]


def helper():
    tree = ast.parse((ROOT / "usr/libexec/mios/mios-unit-presets").read_text())
    ns = dict(pathlib=pathlib, subprocess=subprocess, sys=sys,
              mios_toml=SimpleNamespace(base_view=lambda: {"security": {"preset_hold": {"units": []}}}, LayerError=ValueError))
    exec(compile(ast.Module(body=[n for n in tree.body if isinstance(n, ast.FunctionDef)], type_ignores=[]),
                 "<preset-definitions-only>", "exec"), ns)
    return ns


class PresetEvidence(unittest.TestCase):
    def test_listing_failure_is_not_an_empty_success(self):
        ns = helper()
        ns["systemctl"] = Mock(return_value=SimpleNamespace(returncode=1, stdout="", stderr="synthetic failure"))
        with self.assertRaises(RuntimeError):
            ns["installed"](Path("/synthetic"), "system")

    def apply(self, post):
        tmp = tempfile.TemporaryDirectory(prefix="mios-preset-proof-")
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        ns = helper()
        states = iter([{"fixture.service": "disabled"}, post, {}])
        def installed(*_):
            value = next(states)
            if isinstance(value, Exception):
                raise value
            return value
        ns["installed"] = installed
        ns["roster"] = lambda root, scope: ["fixture.service"] if scope == "system" else []
        ns["install_section"] = lambda *_: "WantedBy=multi-user.target\n"
        ns["systemctl"] = Mock(return_value=SimpleNamespace(returncode=0))
        code = ns["main"](["--root", str(root)])
        return code, root / "var/lib/mios/presets/fixture.service"

    def test_only_confirmed_enabled_state_is_checkpointed(self):
        code, checkpoint = self.apply({"fixture.service": "enabled"})
        self.assertEqual(code, 0)
        self.assertEqual(checkpoint.read_text(), "WantedBy=multi-user.target\n")

    def test_unknown_masked_and_failed_post_listings_write_no_checkpoint(self):
        for post in ({}, {"fixture.service": "masked"}, RuntimeError("synthetic failed listing")):
            with self.subTest(post=post):
                code, checkpoint = self.apply(post)
                self.assertEqual(code, 1)
                self.assertFalse(checkpoint.exists())

    def test_operator_preset_keeps_unit_off_without_checkpoint(self):
        code, checkpoint = self.apply({"fixture.service": "disabled"})
        self.assertEqual(code, 0)
        self.assertFalse(checkpoint.exists())


if __name__ == "__main__":
    unittest.main(verbosity=2)
