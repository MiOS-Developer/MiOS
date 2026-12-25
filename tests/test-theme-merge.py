# AI-hint: mios_toml.edge_insets(), the terminal padding parser, against the table its Rust counterparts are tested with. The dotfiles
#   renderer itself is tested in src/mios-rs/mios-tests/src/theme_and_apps/theme.rs.
# AI-related: usr/lib/mios/mios_toml.py, usr/share/mios/theme/fixtures/edge/padding-cases.tsv
# AI-functions: TestEdgeInsets, main

import os
import sys
import unittest

REPO = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
sys.path.insert(0, os.path.join(REPO, "usr/lib/mios"))
import mios_toml  # noqa: E402

CASES = os.path.join(REPO, "usr/share/mios/theme/fixtures/edge/padding-cases.tsv")


def _read(path):
    with open(path, encoding="utf-8") as fh:
        return fh.read()


class TestEdgeInsets(unittest.TestCase):
    def test_parity_table(self):
        rows = 0
        for line in _read(CASES).splitlines():
            if not line or line.startswith("#"):
                continue
            cols = line.split("\t")
            given = "" if cols[0] == "<empty>" else cols[0].replace("<LF>", "\n")
            try:
                ins = mios_toml.edge_insets({"theme": {"padding": given, "scrollbar_state": "hidden"}})
                got = [str(ins[k]) for k in ("left", "top", "right", "bottom")]
            except mios_toml.EdgeInsetsError as e:
                self.assertEqual(str(e), f"[theme].padding: '{given}' is not a non-negative integer WT padding")
                got = ["ERR"]
            self.assertEqual(got, cols[1:], f"padding {given!r}")
            rows += 1
        self.assertGreaterEqual(rows, 10, "the parity table lost its rows")

    def test_non_string_padding_is_named(self):
        for bad in (True, None, 1.5):
            with self.assertRaisesRegex(mios_toml.EdgeInsetsError, r"\[theme\]\.padding: '%s'" % ("" if bad is None else bad)):
                mios_toml.edge_insets({"theme": {"padding": bad, "scrollbar_state": "hidden"}})

    def test_scrollbar_state(self):
        base = {"padding": "0"}
        self.assertTrue(mios_toml.edge_insets({"theme": dict(base, scrollbar_state="hidden")})["scrollbar_hidden"])
        self.assertFalse(mios_toml.edge_insets({"theme": dict(base, scrollbar_state="always")})["scrollbar_hidden"])
        with self.assertRaisesRegex(mios_toml.EdgeInsetsError, r"\[theme\]\.scrollbar_state: 'off'"):
            mios_toml.edge_insets({"theme": dict(base, scrollbar_state="off")})


if __name__ == "__main__":
    unittest.main()
