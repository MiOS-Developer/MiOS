#!/usr/bin/env python3
"""Task 2011: Rust settings-surface projector (section -> @MIOS:section_key@)."""
import re
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
RS = (ROOT / "src/mios-rs/miosd/src/dotfiles/template.rs").read_text()
TOML = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())


def tokens(section):
    out = {}
    for name in ("identity", section):
        for k, v in TOML.get(name, {}).items():
            if not isinstance(v, (dict, list)):
                out[f"{name}_{k}"] = "True" if v is True else "False" if v is False else str(v)
    return out


def render(tmpl, toks):
    return re.sub(r"@MIOS:([a-z0-9_.-]+)@", lambda m: toks[m.group(1)], tmpl)


class SettingsProjector(unittest.TestCase):
    def test_rust_projector_and_tests_exist(self):
        self.assertIn("pub fn settings_tokens(", RS)
        self.assertIn("settings_surfaces_btop_and_gitconfig_byte_match_committed_artifacts", RS)

    def test_artifacts_match_ssot_projection(self):
        for section, tmpl, art in (("btop", "btop.conf.tmpl", "etc/btop/btop.conf"),
                                   ("gitconfig", "gitconfig.tmpl", "etc/skel/.gitconfig")):
            t = (ROOT / "usr/share/mios/theme/templates" / tmpl).read_text()
            self.assertEqual(render(t, tokens(section)), (ROOT / art).read_text(), art)

    def test_negative_missing_section_or_drift_is_detected(self):
        t = (ROOT / "usr/share/mios/theme/templates/gitconfig.tmpl").read_text()
        with self.assertRaises(KeyError):
            render(t, tokens("nonexistent-section"))
        drifted = tokens("gitconfig")
        drifted["identity_fullname"] = "Somebody Else"
        self.assertNotEqual(render(t, drifted), (ROOT / "etc/skel/.gitconfig").read_text())

    def test_nested_tables_skipped(self):
        self.assertNotIn("gitconfig_core", tokens("gitconfig"))


if __name__ == "__main__":
    unittest.main()
