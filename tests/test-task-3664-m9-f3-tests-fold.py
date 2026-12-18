#!/usr/bin/env python3
# AI-hint: Pins the first tests-domain fold step (task_3664, ADR-0030): the three eBPF suites are one file with the same nine test names, the CI list follows, and the tests ceiling came down.
# AI-related: tests/test-ebpf.py, usr/share/mios/mios.toml
import ast
import re
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FOLDED = ["test-ebpf-trace.py", "test-ebpf-netflow.py", "test-ebpf-flightrec.py"]
NAMES = {
    ("TestEBPFTrace", "test_probe_attach_latency_under_10ms"),
    ("TestEbpfNetflow", "test_bpf_c_source_structure"),
    ("TestEbpfNetflow", "test_files_exist_and_executable"),
    ("TestEbpfNetflow", "test_netflowd_flush_summary"),
    ("TestEbpfFlightrec", "test_bpf_source_exists_and_structures"),
    ("TestEbpfFlightrec", "test_crash_parser_custom_input_file"),
    ("TestEbpfFlightrec", "test_crash_parser_executable"),
    ("TestEbpfFlightrec", "test_crash_parser_json_output"),
    ("TestEbpfFlightrec", "test_crash_parser_markdown_report"),
}
BASE_CEILING = 630


def test_ids(path):
    tree = ast.parse(path.read_text(encoding="utf-8"))
    return {(c.name, f.name) for c in ast.walk(tree) if isinstance(c, ast.ClassDef)
            for f in c.body if isinstance(f, ast.FunctionDef) and f.name.startswith("test_")}


def stale_listed(listed):
    return [n for n in FOLDED if f"tests/{n}" in listed]


def load_toml():
    return tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))


def listed_suites():
    text = (ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8")
    return set(re.findall(r'"(tests/[^"]+)"', text))


class TestsFold(unittest.TestCase):
    def test_one_suite_keeps_every_test_name(self):
        self.assertEqual(test_ids(ROOT / "tests/test-ebpf.py"), NAMES)

    def test_folded_files_are_gone(self):
        for n in FOLDED:
            self.assertFalse((ROOT / "tests" / n).exists(), n)

    def test_ci_list_names_the_new_suite_only(self):
        listed = listed_suites()
        self.assertIn("tests/test-ebpf.py", listed)
        self.assertEqual(stale_listed(listed), [])

    def test_tests_ceiling_lowered(self):
        d = load_toml()["legibility"]["file_budget"]["domains"]["tests"]
        self.assertLess(d["max_files"], BASE_CEILING)

    def test_negative_stale_reference_is_detected(self):
        self.assertEqual(stale_listed({"tests/test-ebpf-trace.py"}), ["test-ebpf-trace.py"])

    def test_negative_missing_name_is_detected(self):
        self.assertNotEqual(NAMES - {("TestEbpfNetflow", "test_bpf_c_source_structure")}, NAMES)


if __name__ == "__main__":
    unittest.main()
