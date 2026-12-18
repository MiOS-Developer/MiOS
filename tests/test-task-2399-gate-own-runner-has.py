#!/usr/bin/env python3
"""Every check_* function defined in the drift gate is called from main().

A defined-but-never-invoked check does not run. Each name is tested on its
own (never by comparing counts, which an unrelated duplicate call would mask).
"""
import re
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
with open(ROOT / "usr" / "share" / "mios" / "mios.toml", "rb") as _f:
    CFG = tomllib.load(_f)["drift"]["runner"]  # [drift.runner]; absent on the base tree
GATE = ROOT / CFG["script"]
ENTRY = CFG["entry_function"]
NAME_RE = re.compile(CFG["check_name_pattern"])

DEF_RE = re.compile(r"^([A-Za-z0-9_]+)\s*\(\)\s*\{", re.M)


def defined_checks(text):
    return [n for n in DEF_RE.findall(text) if NAME_RE.match(n)]


def main_body(text):
    m = re.search(r"^" + re.escape(ENTRY) + r"\(\)\s*\{\s*$", text, re.M)
    if not m:
        raise AssertionError(f"{ENTRY}() not found in the gate")
    end = re.search(r"^\}\s*$", text[m.end():], re.M)
    if not end:
        raise AssertionError("end of main() not found")
    return text[m.end():m.end() + end.start()]


def called_in_main(text):
    """Names invoked as the command word of a non-comment line of main()."""
    called = set()
    for line in main_body(text).splitlines():
        s = line.strip()
        if s.startswith("#"):
            continue
        m = re.match(r"([A-Za-z0-9_]+)(?=\s|;|$|\|\||&&)", s)
        if m and NAME_RE.match(m.group(1)):
            called.add(m.group(1))
    return called


def unwired(text):
    called = called_in_main(text)
    return sorted(n for n in set(defined_checks(text)) if n not in called)


class GateRunnerWiring(unittest.TestCase):
    def test_gate_has_checks(self):
        self.assertGreaterEqual(len(defined_checks(GATE.read_text())), CFG["min_checks"])

    def test_every_check_is_wired_into_main(self):
        self.assertEqual(unwired(GATE.read_text()), [],
                         "check_* defined in 98-drift-checks.sh but never called from main()")

    def test_negative_unwired_stub_is_caught(self):
        text = GATE.read_text()
        text = text.replace("\n" + ENTRY + "() {", "\ncheck_zz_stub() { :; }\n\n" + ENTRY + "() {", 1)
        self.assertEqual(unwired(text), ["check_zz_stub"])

    def test_negative_duplicate_other_call_does_not_mask(self):
        # Counts would match here; per-name checking must still fail.
        text = GATE.read_text()
        text = text.replace("\n" + ENTRY + "() {", "\ncheck_zz_stub() { :; }\n\n" + ENTRY + "() {", 1)
        text = text.replace("    check_gate_registry\n", "    check_gate_registry\n    check_gate_registry\n", 1)
        self.assertEqual(unwired(text), ["check_zz_stub"])

    def test_negative_comment_or_dispatch_is_not_a_call(self):
        text = GATE.read_text()
        text = text.replace("\n" + ENTRY + "() {", "\ncheck_zz_stub() { :; }\n\n" + ENTRY + "() {", 1)
        text = text.replace("    check_gate_registry\n", "    check_gate_registry\n    # check_zz_stub\n", 1)
        self.assertEqual(unwired(text), ["check_zz_stub"])

    def test_wiring_clears_it(self):
        text = GATE.read_text()
        text = text.replace("\n" + ENTRY + "() {", "\ncheck_zz_stub() { :; }\n\n" + ENTRY + "() {", 1)
        text = text.replace("    check_gate_registry\n", "    check_gate_registry\n    check_zz_stub\n", 1)
        self.assertEqual(unwired(text), [])


if __name__ == "__main__":
    unittest.main()
