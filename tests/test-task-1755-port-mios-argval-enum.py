#!/usr/bin/env python3
# AI-hint: Task 1755 gate: mios_argval native port wiring, [migration] use_rust_argval toggle, and byte-identical reject-message golden.
# AI-related: usr/lib/mios/agent-pipe/mios_argval.py, tools/native/mios-argval/, usr/share/mios/mios.toml
import json, os, sys, types, unittest, tomllib
from unittest import mock

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CRATE = os.path.join(ROOT, "tools", "native", "mios-argval")
sys.path.insert(0, os.path.join(ROOT, "usr", "lib", "mios", "agent-pipe"))
import mios_argval as av  # noqa: E402

GOLD = json.load(open(os.path.join(CRATE, "tests", "golden-cases.json")))
WANT = json.load(open(os.path.join(CRATE, "tests", "golden-messages.json")))


def _stub(calls):
    m = types.ModuleType("mios_argval_native")
    def validate_enum_args(cat, syn, tool, args):
        calls.append(tool)
        return "NATIVE"
    m.validate_enum_args = validate_enum_args
    return m


class ArgvalPort(unittest.TestCase):
    def setUp(self):
        av.configure(GOLD["catalog"], GOLD["synonyms"])

    def test_crate_registered(self):
        self.assertTrue(os.path.isfile(os.path.join(CRATE, "src", "lib.rs")))
        ws = tomllib.load(open(os.path.join(ROOT, "tools", "native", "Cargo.toml"), "rb"))
        self.assertIn("mios-argval", ws["workspace"]["members"])

    def test_toggle_declared_in_ssot(self):
        t = tomllib.load(open(os.path.join(ROOT, "usr", "share", "mios", "mios.toml"), "rb"))
        self.assertIn("use_rust_argval", t["migration"])

    def test_python_body_matches_golden(self):
        with mock.patch.dict(os.environ, {"MIOS_USE_RUST_ARGVAL": "0"}):
            got = [av._validate_enum_args(c["tool"], c["args"]) for c in GOLD["cases"]]
        self.assertEqual(got, WANT)

    def test_toggle_on_uses_native(self):
        calls = []
        with mock.patch.dict(os.environ, {"MIOS_USE_RUST_ARGVAL": "1"}), \
             mock.patch.dict(sys.modules, {"mios_argval_native": _stub(calls)}):
            self.assertEqual(av._validate_enum_args("svc", {"mode": "x"}), "NATIVE")
        self.assertEqual(calls, ["svc"])

    def test_toggle_off_never_calls_native(self):
        calls = []
        with mock.patch.dict(os.environ, {"MIOS_USE_RUST_ARGVAL": "0"}), \
             mock.patch.dict(sys.modules, {"mios_argval_native": _stub(calls)}):
            self.assertIn("not allowed", av._validate_enum_args("svc", {"mode": "x"}))
        self.assertEqual(calls, [])

    def test_degrade_open_when_native_missing_or_raises(self):
        bad = types.ModuleType("mios_argval_native")
        bad.validate_enum_args = mock.Mock(side_effect=RuntimeError("boom"))
        with mock.patch.dict(os.environ, {"MIOS_USE_RUST_ARGVAL": "1"}):
            with mock.patch.dict(sys.modules, {"mios_argval_native": None}):
                self.assertIn("not allowed", av._validate_enum_args("svc", {"mode": "x"}))
            with mock.patch.dict(sys.modules, {"mios_argval_native": bad}):
                self.assertIn("not allowed", av._validate_enum_args("svc", {"mode": "x"}))

    def test_tuple_args_stay_on_python_path(self):
        calls = []
        with mock.patch.dict(os.environ, {"MIOS_USE_RUST_ARGVAL": "1"}), \
             mock.patch.dict(sys.modules, {"mios_argval_native": _stub(calls)}):
            msg = av._validate_enum_args("svc", {"mode": ("a", "b")})
        self.assertIn("('a', 'b')", msg)
        self.assertEqual(calls, [])

    def test_allowed_value_not_sent_native_without_args(self):
        calls = []
        with mock.patch.dict(os.environ, {"MIOS_USE_RUST_ARGVAL": "1"}), \
             mock.patch.dict(sys.modules, {"mios_argval_native": _stub(calls)}):
            self.assertIsNone(av._validate_enum_args("svc", {}))
        self.assertEqual(calls, [])


if __name__ == "__main__":
    unittest.main()
