#!/usr/bin/env python3
# AI-hint: task_1780 - agent-pipe no longer replaces os.environ; quotes are stripped at read by env_str.
"""Task 1780: the global os.environ wrapper is gone, env_str is the typed reader."""
from __future__ import annotations

import collections.abc
import os
import re
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PIPE = ROOT / "usr" / "lib" / "mios" / "agent-pipe"
sys.path.insert(0, str(PIPE))


class _OldStripped(collections.abc.MutableMapping):
    """The removed wrapper, kept here only as the parity oracle."""
    def __init__(self, o): self._o = o
    def __getitem__(self, k):
        v = self._o[k]
        return v.strip("'\"") if isinstance(v, str) else v
    def __setitem__(self, k, v): self._o[k] = v
    def __delitem__(self, k): del self._o[k]
    def __iter__(self): return iter(self._o)
    def __len__(self): return len(self._o)


FIXTURE = {
    "MIOS_T_PLAIN": "http://localhost:8500/v1",
    "MIOS_T_DQ": '"quoted"',
    "MIOS_T_SQ": "'single'",
    "MIOS_T_EMPTY": "",
    "MIOS_T_ONLYQ": '""',
    "MIOS_T_INNER": 'a"b',
}


class EnvStrTests(unittest.TestCase):
    def setUp(self):
        from mios_pipe.kernel.config import env_str
        self.env_str = env_str
        self._saved = {k: os.environ.get(k) for k in list(FIXTURE) + ["MIOS_T_UNSET"]}
        os.environ.pop("MIOS_T_UNSET", None)
        os.environ.update(FIXTURE)

    def tearDown(self):
        for k, v in self._saved.items():
            if v is None:
                os.environ.pop(k, None)
            else:
                os.environ[k] = v

    def test_parity_golden_with_old_mapping(self):
        old = _OldStripped(os.environ)
        for k in list(FIXTURE) + ["MIOS_T_UNSET"]:
            for d in ("", "dflt"):
                self.assertEqual(self.env_str(k, d), old.get(k, d), (k, d))

    def test_default_semantics(self):
        self.assertEqual(self.env_str("MIOS_T_UNSET", "lit"), "lit")
        self.assertEqual(self.env_str("MIOS_T_UNSET"), "")
        self.assertEqual(self.env_str("MIOS_T_EMPTY", "lit"), "")   # set-but-empty is not unset
        self.assertEqual(self.env_str("MIOS_T_DQ"), "quoted")
        self.assertEqual(self.env_str("MIOS_T_INNER"), 'a"b')

    def test_environ_is_untouched(self):
        self.assertIs(type(os.environ), type(os.environ))
        self.assertEqual(os.environ["MIOS_T_DQ"], '"quoted"')   # raw value, not stripped


class SourceTests(unittest.TestCase):
    def _py(self):
        yield PIPE / "server.py"
        yield from (PIPE / "mios_pipe").rglob("*.py")

    def test_no_environ_assignment_or_wrapper(self):
        pat = re.compile(r"^\s*os\.environ\s*=[^=]", re.M)
        for f in self._py():
            t = f.read_text()
            self.assertIsNone(pat.search(t), f)
            self.assertNotIn("_StrippedEnviron", t, f)

    def test_no_raw_environ_get_in_server_or_kernel_package(self):
        for f in self._py():
            if (f.name == "config.py" and f.parent.name == "kernel") or f == PIPE / "mios_pipe" / "__init__.py":
                continue   # env_str itself; the import-time empty-var sanitizer needs the raw value
            self.assertNotIn("os.environ.get(", f.read_text(), f)

    def test_drift_gate_has_negative_grep(self):
        self.assertIn("replaces os.environ", (ROOT / "automation" / "98-drift-checks.sh").read_text())


if __name__ == "__main__":
    unittest.main()
