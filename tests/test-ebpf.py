#!/usr/bin/env python3
# AI-hint: One eBPF suite (ADR-0030 tests fold): probe attach/overhead (task_663, task_664), netflow probe + collector (task_455), flight recorder + crash parser (task_460). Test class and method names are those of the three suites this replaces.
# AI-doc: usr/share/doc/mios/manual/ch17-defense-in-depth-hardening.md, usr/share/doc/mios/manual/ch45-diagnostic-tools-and-profilers.md
# AI-related: usr/libexec/mios/diag/ebpf_trace.py
from __future__ import annotations

import json
import os
import pathlib
import subprocess
import sys
import tempfile
import unittest

_HERE = os.path.dirname(os.path.abspath(__file__))
_ROOT = os.path.normpath(os.path.join(_HERE, ".."))
sys.path.insert(0, os.path.join(_ROOT, "usr", "libexec", "mios", "diag"))

from ebpf_trace import MAX_CPU_OVERHEAD_PCT, MAX_PROBE_ATTACH_MS, EBPFTracerManager  # noqa: E402

_BPF_SRC = os.path.join(_ROOT, "usr", "src", "bpf", "mios_netflow.bpf.c")
_NETFLOWD_BIN = os.path.join(_ROOT, "usr", "libexec", "mios", "mios-netflowd")


_BPF_SOURCE = os.path.join(_ROOT, "usr", "src", "bpf", "mios_flightrec.bpf.c")
_PARSE_BIN = os.path.join(_ROOT, "usr", "libexec", "mios", "mios-crash-parse")


class TestEBPFTrace(unittest.TestCase):
    def setUp(self):
        self.tracer = EBPFTracerManager(dry_run=True)

    def test_probe_attach_latency_under_10ms(self):
        """Test eBPF probe compilation and load completes in <10ms."""
        res = self.tracer.attach_probe("tcpretrans")
        self.assertTrue(res.is_attached)
        self.assertLess(res.attach_latency_ms, MAX_PROBE_ATTACH_MS)
        self.assertLess(res.cpu_overhead_pct, MAX_CPU_OVERHEAD_PCT)


class TestEbpfNetflow(unittest.TestCase):
    """Validates eBPF flow probe and collector daemon."""

    def test_files_exist_and_executable(self):
        self.assertTrue(os.path.isfile(_BPF_SRC), f"Missing {_BPF_SRC}")
        self.assertTrue(os.path.isfile(_NETFLOWD_BIN), f"Missing {_NETFLOWD_BIN}")
        self.assertTrue(os.access(_NETFLOWD_BIN, os.X_OK), f"Not executable: {_NETFLOWD_BIN}")

    def test_bpf_c_source_structure(self):
        with open(_BPF_SRC, "r", encoding="utf-8") as f:
            code = f.read()

        self.assertIn("BPF_MAP_TYPE_PERCPU_HASH", code)
        self.assertIn("BPF_MAP_TYPE_RINGBUF", code)
        self.assertIn("struct flow_key_t", code)
        self.assertIn("struct flow_metrics_t", code)
        self.assertIn('SEC("tc")', code)
        self.assertIn("bpf_map_lookup_elem", code)

    def test_netflowd_flush_summary(self):
        res = subprocess.run(
            [_NETFLOWD_BIN, "--mock", "--flush-once", "--json", "--interval", "10.0"],
            capture_output=True,
            text=True,
        )
        self.assertEqual(res.returncode, 0, f"Netflowd failed: {res.stderr}")
        data = json.loads(res.stdout)

        self.assertEqual(data.get("window_sec"), 10.0)
        self.assertTrue(data.get("flow_count", 0) > 0)
        self.assertTrue(data.get("total_packets", 0) > 0)
        self.assertTrue(data.get("total_bytes", 0) > 0)
        self.assertIn("flows", data)
        self.assertIsInstance(data["flows"], list)


class TestEbpfFlightrec(unittest.TestCase):
    """Validates in-kernel eBPF flight recorder definitions and crash parser functionality."""

    def test_bpf_source_exists_and_structures(self):
        self.assertTrue(os.path.isfile(_BPF_SOURCE), f"Missing {_BPF_SOURCE}")
        content = pathlib.Path(_BPF_SOURCE).read_text(encoding="utf-8")
        self.assertIn("BPF_MAP_TYPE_ARRAY", content)
        self.assertIn("BPF_MAP_TYPE_RINGBUF", content)
        self.assertIn("struct flight_record_t", content)
        self.assertIn("EVENT_TYPE_PANIC", content)
        self.assertIn("trace_panic", content)

    def test_crash_parser_executable(self):
        self.assertTrue(os.path.isfile(_PARSE_BIN), f"Missing {_PARSE_BIN}")
        self.assertTrue(os.access(_PARSE_BIN, os.X_OK), f"{_PARSE_BIN} not executable")

    def test_crash_parser_markdown_report(self):
        res = subprocess.run([_PARSE_BIN], capture_output=True, text=True)
        self.assertEqual(res.returncode, 0, f"Error: {res.stderr}")
        self.assertIn("# MiOS Kernel Crash Diagnostic Report", res.stdout)
        self.assertIn("Diagnostic Summary", res.stdout)
        self.assertIn("Pre-Panic Timeline (Last 60 Seconds)", res.stdout)
        self.assertIn("Subsystem Event Distribution", res.stdout)

    def test_crash_parser_json_output(self):
        res = subprocess.run([_PARSE_BIN, "--json"], capture_output=True, text=True)
        self.assertEqual(res.returncode, 0, f"Error: {res.stderr}")
        data = json.loads(res.stdout)
        self.assertIsInstance(data, list)
        self.assertGreater(len(data), 0)
        first = data[0]
        self.assertIn("timestamp_ns", first)
        self.assertIn("pid", first)
        self.assertIn("comm", first)
        self.assertIn("event_type", first)

    def test_crash_parser_custom_input_file(self):
        custom_events = [
            {
                "timestamp_ns": 1000000000,
                "pid": 4242,
                "tid": 4242,
                "event_type": "SYSCALL",
                "latency_us": 12,
                "comm": "custom-agent",
                "detail": "test_agent_entry",
            },
            {
                "timestamp_ns": 1000050000,
                "pid": 4242,
                "tid": 4242,
                "event_type": "PANIC",
                "latency_us": 0,
                "comm": "custom-agent",
                "detail": "fatal_kernel_trap",
            },
        ]
        with tempfile.NamedTemporaryFile("w", suffix=".json", delete=False) as tf:
            json.dump(custom_events, tf)
            tf_path = tf.name

        try:
            res = subprocess.run([_PARSE_BIN, tf_path], capture_output=True, text=True)
            self.assertEqual(res.returncode, 0, f"Error: {res.stderr}")
            self.assertIn("custom-agent", res.stdout)
            self.assertIn("fatal_kernel_trap", res.stdout)
            self.assertIn("4242", res.stdout)
        finally:
            if os.path.exists(tf_path):
                os.remove(tf_path)


if __name__ == "__main__":
    unittest.main()
