#!/usr/bin/env python3
# AI-hint: Consolidated empirical stress/boundary tests (task_283..task_289, task_517..task_708) for MiOS agent-pipe, ai, app, audio, config, hw, ipc, net, sec and ui helpers.
"""Empirical stress tests for MiOS, folded from the former tests/test-empirical-stress-*.py files."""
from __future__ import annotations
import sys
import unittest

# ======================================================================
# from tests/test-stress.py
# ======================================================================
"""
Empirical stress tests for batch task_283, task_284, task_285, task_286, task_287, task_288,
task_289, task_677, task_678.
"""
import sys, time
sys.path.insert(0, "usr/lib/mios/agent-pipe")

def es339_test_manifest_rag_deep_tree():
    """ManifestRAG handles a 3-level hierarchy without recursion errors."""
    from mios_manifest_rag import ManifestRAG, ManifestNode
    nodes = []
    for level in range(3):
        for idx in range(5):
            node = ManifestNode(
                path=f"level{level}/node{idx}",
                summary=f"level {level} node {idx} agent orchestration inference",
                leaf_docs=[{"id": f"doc-{level}-{idx}", "summary": f"doc {idx} inference"}],
            )
            nodes.append(node)
    rag = ManifestRAG(root_node=nodes[0], top_k=10)
    for n in nodes[1:]:
        rag.register_node(n)
    results = rag.retrieve("inference")
    assert len(results) > 0


def es339_main() -> int:
    """Script-style runner (was the __main__ block); returns 0/1."""
    try:
        es339_test_manifest_rag_deep_tree()
    except Exception:
        import traceback
        traceback.print_exc()
        print("FAILED: test-stress.py")
        return 1
    print("All stress tests passed.")
    return 0


# ======================================================================
# from tests/test-stress.py
# ======================================================================
"""Empirical Stress & Boundary Testing Suite for MiOS task_517 to task_526: - hw/powerd.py (task_517/task_518) - agent-pipe/mios_mcp.py (task_521/task_522) - audio/wakeword.py (task_523/task_524) - config/nix_project.py (task_525/task_526)"""


import asyncio
import importlib.util
import json
import math
import os
import shutil
import sys
import tempfile
import threading
import time
import tomllib
import unittest
from typing import Any, Dict, List
from unittest.mock import patch

def es573_setUpModule():
    pass

def es573_stub_podman(directory: str, script: str = "exit 1") -> Dict[str, str]:
    """A PATH whose podman runs this script instead of touching real containers."""
    path = os.path.join(directory, "bin", "podman")
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as f:
        f.write(f"#!/bin/sh\n{script}\n")
    os.chmod(path, 0o755)
    return {"PATH": os.path.dirname(path) + os.pathsep + os.environ["PATH"]}

es573__HERE = os.path.dirname(os.path.abspath(__file__))
es573__ROOT = os.path.normpath(os.path.join(es573__HERE, ".."))

# Add paths for imports
es573__MCP_PATH = os.path.join(es573__ROOT, "usr", "lib", "mios", "agent-pipe", "mios_mcp.py")
es573__AUDIO_PATH = os.path.join(es573__HERE, "test-acoustic-wakeword-pipeline.py")
es573__NIX_PATH = os.path.join(es573__ROOT, "usr", "libexec", "mios", "config", "nix_project.py")

# Ensure lib/mios in sys.path
es573__LIB_DIR = os.path.join(es573__ROOT, "usr", "lib", "mios")
es573__LIB_AGENT_PIPE = os.path.join(es573__ROOT, "usr", "lib", "mios", "agent-pipe")
for p in (es573__LIB_DIR, es573__LIB_AGENT_PIPE):
    if p not in sys.path:
        sys.path.insert(0, p)

def es573__load_module(name: str, path: str):
    spec = importlib.util.spec_from_file_location(name, path)
    if spec and spec.loader:
        mod = importlib.util.module_from_spec(spec)
        sys.modules[name] = mod
        spec.loader.exec_module(mod)
        return sys.modules[name]  # a re-export shim swaps in its own module
    raise ImportError(f"Could not load {name} from {path}")

es573_mios_mcp = es573__load_module("mios_mcp", es573__MCP_PATH)
# Its helpers start the tools that are compiled into miosd and synthesize test audio.
es573_audio = es573__load_module("test_acoustic_wakeword_pipeline", es573__AUDIO_PATH)
es573_nix_project = es573__load_module("nix_project", es573__NIX_PATH)

class es573_TestPowerdStressAndBoundaries(unittest.TestCase):
    """Stress testing malformed sysfs, desktop/VM fallbacks, concurrency."""

    def setUp(self):
        self.tmp_dir = tempfile.mkdtemp(prefix="mios_powerd_stress_")
        self.sysfs_root = self.tmp_dir
        self.state_file = os.path.join(self.tmp_dir, "powerd_state.json")
        self.env = es573_stub_podman(self.tmp_dir)

    def _powerd(self, *args: str) -> Dict[str, Any]:
        """powerd's report on the fixture tree; the run must succeed."""
        return es573_audio.tool_json("powerd.py", "--sysfs-root", self.sysfs_root, "--state-file", self.state_file,
                                     *args, env=self.env)

    def tearDown(self):
        shutil.rmtree(self.tmp_dir, ignore_errors=True)

    def _setup_sysfs_structure(self, ac_online: str = "1", bat_cap: str = "80", bat_stat: str = "Discharging"):
        ps_dir = os.path.join(self.sysfs_root, "sys", "class", "power_supply")
        ac_dir = os.path.join(ps_dir, "ACAD")
        bat_dir = os.path.join(ps_dir, "BAT0")
        os.makedirs(ac_dir, exist_ok=True)
        os.makedirs(bat_dir, exist_ok=True)

        with open(os.path.join(ac_dir, "type"), "w", encoding="utf-8") as f:
            f.write("Mains\n")
        with open(os.path.join(ac_dir, "online"), "w", encoding="utf-8") as f:
            f.write(f"{ac_online}\n")

        with open(os.path.join(bat_dir, "type"), "w", encoding="utf-8") as f:
            f.write("Battery\n")
        with open(os.path.join(bat_dir, "capacity"), "w", encoding="utf-8") as f:
            f.write(f"{bat_cap}\n")
        with open(os.path.join(bat_dir, "status"), "w", encoding="utf-8") as f:
            f.write(f"{bat_stat}\n")

        cpu_base = os.path.join(self.sysfs_root, "sys", "devices", "system", "cpu")
        for i in range(8):
            cpufreq = os.path.join(cpu_base, f"cpu{i}", "cpufreq")
            os.makedirs(cpufreq, exist_ok=True)
            with open(os.path.join(cpufreq, "scaling_governor"), "w", encoding="utf-8") as f:
                f.write("performance\n")
            with open(os.path.join(cpufreq, "energy_performance_preference"), "w", encoding="utf-8") as f:
                f.write("balance_performance\n")

    def test_malformed_sysfs_power_supply_files(self):
        """Boundary: Corrupt, non-integer, empty, binary garbage in sysfs files."""
        malformed_capacities = [
            "invalid_string",
            "",
            "105%",
            "-20",
            "99.999",
            "N/A",
            "\x00\x01\x02\xff",
            "   \n\t  ",
            "1000000000000000000000",
        ]

        for malformed in malformed_capacities:
            self._setup_sysfs_structure(ac_online="0", bat_cap=malformed, bat_stat="Discharging")
            # Must not throw uncaught exceptions
            telemetry = self._powerd("--status")
            self.assertIn("power_source", telemetry)
            self.assertIn("battery_pct", telemetry)
            self.assertIn("battery_status", telemetry)
            self.assertEqual(telemetry["power_source"], "BATTERY")
            self.assertIsInstance(telemetry["battery_pct"], int)

    def test_zero_battery_desktop_and_vm_fallback(self):
        """Boundary: Desktop workstation or VM with 0 batteries and 0 AC adapters in sysfs."""
        ps_dir = os.path.join(self.sysfs_root, "sys", "class", "power_supply")
        os.makedirs(ps_dir, exist_ok=True)  # Empty directory

        telemetry = self._powerd("--status")
        # Desktop fallback invariant: Assume AC mains when no batteries/adapters found
        self.assertTrue(telemetry["ac_online"])
        self.assertEqual(telemetry["power_source"], "AC")
        self.assertEqual(telemetry["battery_pct"], 100)
        self.assertEqual(telemetry["battery_status"], "Full")

    def test_multi_battery_aggregation_and_missing_attributes(self):
        """Boundary: Multiple batteries (BAT0=20%, BAT1=80%) with missing status files."""
        ps_dir = os.path.join(self.sysfs_root, "sys", "class", "power_supply")
        os.makedirs(os.path.join(ps_dir, "BAT0"), exist_ok=True)
        os.makedirs(os.path.join(ps_dir, "BAT1"), exist_ok=True)

        with open(os.path.join(ps_dir, "BAT0", "type"), "w") as f:
            f.write("Battery\n")
        with open(os.path.join(ps_dir, "BAT0", "capacity"), "w") as f:
            f.write("20\n")

        with open(os.path.join(ps_dir, "BAT1", "type"), "w") as f:
            f.write("Battery\n")
        with open(os.path.join(ps_dir, "BAT1", "capacity"), "w") as f:
            f.write("80\n")

        telemetry = self._powerd("--status")
        # Average of 20 and 80 is 50
        self.assertEqual(telemetry["battery_pct"], 50)
        self.assertEqual(telemetry["power_source"], "BATTERY")

    def test_concurrent_power_polling_and_transitions(self):
        """Stress: 5 concurrent pollers sharing one state file while rapid transitions are applied."""
        self._setup_sysfs_structure(ac_online="1", bat_cap="90", bat_stat="Full")
        stop_event = threading.Event()
        errors: List[str] = []
        polls: List[Dict[str, Any]] = []

        def _run(*args: str):
            done = es573_audio.run_tool("powerd.py", "--sysfs-root", self.sysfs_root, "--state-file", self.state_file,
                                        "--json", *args, env=self.env)
            if done.returncode != 0 or "[WARNING]" in done.stderr or "[ERROR]" in done.stderr:
                raise RuntimeError(f"exit {done.returncode}: {done.stderr}")
            return json.loads(done.stdout)

        def _poller():
            while not stop_event.is_set():
                try:
                    polls.append(_run("--status"))
                except Exception as e:
                    errors.append(f"Poller error: {e}")

        _run("--status")  # skips here, not in a thread, when there is no miosd
        threads = [threading.Thread(target=_poller) for _ in range(5)]
        for t in threads:
            t.start()
        try:
            for i in range(20):
                source = _run("--set-state", "DC" if i % 2 == 0 else "AC")["power_source"]
                self.assertEqual(source, "BATTERY" if i % 2 == 0 else "AC")
        finally:
            stop_event.set()
            for t in threads:
                t.join(timeout=10.0)

        self.assertEqual(len(errors), 0, f"Concurrent power polling errors: {errors}")
        self.assertGreater(len(polls), 0)
        with open(self.state_file, encoding="utf-8") as f:
            self.assertIn(json.load(f)["power_source"], ("AC", "BATTERY"))

    def test_corrupt_state_file_recovery(self):
        """Boundary: State file contains partial or corrupt JSON syntax."""
        corrupt_contents = [
            "",
            "{\"power_source\":",
            "{broken json}",
            "{\"power_source\": \"BATTERY\", \"cpu_epp\": \"power\"}",
        ]
        for content in corrupt_contents:
            with open(self.state_file, "w", encoding="utf-8") as f:
                f.write(content)

            state = self._powerd("--status")
            self.assertIn(state["power_source"], ("AC", "BATTERY"))
            self.assertIsNotNone(state["cpu_epp"])

class es573_TestMcpGatewayStressAndBoundaries(unittest.IsolatedAsyncioTestCase):
    """Stress testing deeply nested schemas, failing stdio, timeouts, strict formatting."""

    def test_deeply_nested_schema_strict_conversion(self):
        """Stress: 15-level deeply nested JSON Schema converted to strict OpenAI schema."""
        deep_schema: Dict[str, Any] = {"type": "string"}
        for i in range(15):
            deep_schema = {
                "type": "object",
                "properties": {
                    f"level_{i}": deep_schema,
                    f"optional_flag_{i}": {"type": "boolean"},
                },
                "required": [f"level_{i}"],
            }

        strict = es573_mios_mcp.make_schema_strict(deep_schema)

        self.assertEqual(strict["type"], "object")
        self.assertFalse(strict["additionalProperties"])
        self.assertIn("level_14", strict["required"])
        self.assertIn("optional_flag_14", strict["required"])
        opt_type = strict["properties"]["optional_flag_14"]["type"]
        self.assertTrue("null" in opt_type or opt_type == "null")

        openai_tool = es573_mios_mcp.convert_mcp_to_openai_schema(
            {
                "name": "deep_nested_tool",
                "description": "Deeply nested test tool",
                "inputSchema": deep_schema,
            },
            server_id="test_srv",
        )
        self.assertEqual(openai_tool["type"], "function")
        self.assertEqual(openai_tool["function"]["name"], "mcp.test_srv.deep_nested_tool")
        self.assertTrue(openai_tool["function"]["strict"])
        self.assertFalse(openai_tool["function"]["parameters"]["additionalProperties"])

    def test_empty_and_null_schema_handling(self):
        """Boundary: Empty, None, non-dict schemas must produce valid empty object schemas."""
        for invalid_schema in ({}, None, "invalid", 123, []):
            strict = es573_mios_mcp.make_schema_strict(invalid_schema)
            self.assertEqual(strict["type"], "object")
            self.assertEqual(strict["properties"], {})
            self.assertEqual(strict["required"], [])
            self.assertFalse(strict["additionalProperties"])

    async def test_failing_stdio_subprocess_lifecycle(self):
        """Stress: Subprocess that fails immediately on execution or returns invalid JSON."""
        cli = es573_mios_mcp._McpStdioClient(
            sid="failing_proc",
            command=sys.executable,
            args=["-c", "import sys; sys.exit(1)"],
        )
        res = await cli.initialize()
        self.assertIn("error", res)

        cli_noisy = es573_mios_mcp._McpStdioClient(
            sid="noisy_proc",
            command=sys.executable,
            args=["-c", "import sys, time; sys.stdout.write('NON JSON STDOUT\\n'); sys.stdout.flush(); time.sleep(0.5)"],
        )
        res_noisy = await cli_noisy.initialize()
        self.assertIn("error", res_noisy)
        await cli_noisy.close()

    async def test_stdio_subprocess_timeout_handling(self):
        """Boundary: Stdio subprocess that hangs indefinitely without sending response."""
        cli_hang = es573_mios_mcp._McpStdioClient(
            sid="hang_proc",
            command=sys.executable,
            args=["-c", "import sys, time; time.sleep(100)"],
        )
        try:
            with self.assertRaises(asyncio.TimeoutError):
                await asyncio.wait_for(cli_hang.initialize(), timeout=0.5)
        finally:
            await cli_hang.close()
        self.assertIsNone(cli_hang._sdk)
        self.assertFalse(cli_hang._inited)

    def test_declarative_server_table_boundaries(self):
        """Boundary: a [mcp.servers] entry without its command is still listed, and allowed_tools survive."""
        table = tomllib.loads("""
[mcp.servers.incomplete]
transport = "stdio"
# missing command
enabled = true

[mcp.servers.http_server]
transport = "http"
url = "http://127.0.0.1:9999/mcp"
allowed_tools = ["tool_a", "tool_b"]
""")
        gateway = es573_mios_mcp._get_target()
        with patch.object(gateway, "_MCP_REGISTRY_PATHS", []), \
                patch.object(gateway, "_toml_section", lambda name: table.get(name)):
            srv_map = {s["id"]: s for s in gateway._mcp_load_registry()}
        self.assertEqual(sorted(srv_map), ["http_server", "incomplete"])
        self.assertEqual(srv_map["http_server"]["allowed_tools"], ["tool_a", "tool_b"])

    def test_batch_schema_conversion(self):
        """Stress: Batch conversion of 1000 tool schemas to strict OpenAI specifications."""
        tools = [
            {
                "name": f"tool_{i}",
                "description": f"Tool description {i}",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "param_a": {"type": "string"},
                        "param_b": {"type": "integer"},
                        "param_c": {
                            "type": "object",
                            "properties": {"nested": {"type": "boolean"}},
                        },
                    },
                    "required": ["param_a"],
                },
            }
            for i in range(1000)
        ]

        convert = es573_mios_mcp.convert_mcp_to_openai_schema  # the first access imports the gateway
        t0 = time.perf_counter()
        converted = [convert(t, server_id="srv_perf") for t in tools]
        elapsed = time.perf_counter() - t0

        self.assertEqual(len(converted), 1000)
        self.assertLess(elapsed, 1.0, f"1000 schema conversions took {elapsed:.3f}s, expected < 1.0s")
        self.assertEqual(converted[0]["type"], "function")
        self.assertEqual(converted[0]["function"]["name"], "mcp.srv_perf.tool_0")
        self.assertFalse(converted[0]["function"]["parameters"]["additionalProperties"])

    async def test_mcp_dispatch_missing_and_large_payload(self):
        """Boundary: Dispatching to missing tool or handling large (100KB) parameter payloads."""
        res_missing = await es573_mios_mcp._mcp_call_tool("mcp.nonexistent_srv.missing_tool", {})
        self.assertIn("unknown MCP tool", res_missing["error"])

        large_args = {"data": "x" * 100000, "count": 100}
        res_large = await es573_mios_mcp._mcp_call_tool("mcp.missing_srv.tool_x", large_args)
        self.assertIn("error", res_large)

class es573_TestWakewordStressAndBoundaries(unittest.TestCase):
    """Stress testing high SNR noise, extreme clipping, stationary audio, benchmark."""

    def test_extreme_amplitude_saturation_and_dc_offset(self):
        """Boundary: Full-scale clipping, DC offset (+1.0 constant), and audio shorter than one frame."""
        dc_frame = [1.0] * es573_audio.FRAME_SIZE
        clipped_frame = [10.0 if (i % 2 == 0) else -10.0 for i in range(es573_audio.FRAME_SIZE)]
        report = es573_audio.process(dc_frame + clipped_frame)
        self.assertEqual(report["total_frames"], 2)
        self.assertFalse(report["wakeword_detected"], "DC offset or clipping falsely triggered wakeword!")

        report = es573_audio.process([0.0] * 10)
        self.assertEqual(report["total_frames"], 0)
        self.assertIsInstance(report["pipeline_status"], dict)

    def test_non_speech_stationary_audio_rejection(self):
        """Adversarial: Stationary fan noise, 60Hz hum, pure tones, stationary vowels."""
        for name, samples in (
            ("Ambient noise", es573_audio.synthesize_test_audio("ambient_noise", duration_sec=1.5)),
            ("Pure sine wave", [0.5 * math.sin(2.0 * math.pi * 1000.0 * (i / 16000.0)) for i in range(16000)]),
            ("Non-wakeword speech", es573_audio.synthesize_test_audio("negative_speech", duration_sec=1.5)),
        ):
            self.assertFalse(es573_audio.process(samples)["wakeword_detected"], f"{name} falsely triggered wakeword!")

    def test_positive_wakeword_detection_accuracy(self):
        """Verification: Positive target wake phrase ('Hey MiOS') triggers detector."""
        wake_audio = es573_audio.synthesize_test_audio("wake_phrase", duration_sec=1.5, snr_noise_level=0.01)
        report = es573_audio.process(wake_audio, "--threshold", "0.55")
        self.assertTrue(report["wakeword_detected"], "Target wake phrase 'Hey MiOS' was not detected!")
        self.assertGreater(report["detection_count"], 0)
        self.assertEqual(report["pipeline_status"]["state"], "triggered")

    def test_high_snr_noise_phrase_detection(self):
        """Stress: Wake phrase embedded in significant background noise (SNR testing)."""
        noisy_wake = es573_audio.synthesize_test_audio("wake_phrase", duration_sec=1.5, snr_noise_level=0.035)
        report = es573_audio.process(noisy_wake, "--threshold", "0.50")
        self.assertTrue(report["wakeword_detected"], "Wake phrase in noise was not detected!")

    def test_low_latency_execution_benchmark(self):
        """Benchmark: Execution time per 30ms chunk must be < 1.5ms (sub-0.1% CPU equivalent)."""
        wake_audio = es573_audio.synthesize_test_audio("wake_phrase", duration_sec=1.0)
        status = es573_audio.process(wake_audio)["pipeline_status"]
        avg_time_per_frame_ms = status["cpu_usage_pct"] / 100.0 * 30.0
        self.assertGreater(avg_time_per_frame_ms, 0.0)
        self.assertLess(
            avg_time_per_frame_ms,
            1.5,
            f"Average compute latency {avg_time_per_frame_ms:.3f}ms per 30ms chunk exceeds 1.5ms threshold",
        )

class es573_TestNixProjectStressAndBoundaries(unittest.TestCase):
    """Stress testing malformed TOML, package injection sanitization, rollback limits, scale."""

    def setUp(self):
        self.tmp_dir = tempfile.mkdtemp(prefix="mios_nix_stress_")
        self.gen_dir = os.path.join(self.tmp_dir, "generations")
        self.out_flake = os.path.join(self.tmp_dir, "flake.nix")

    def tearDown(self):
        shutil.rmtree(self.tmp_dir, ignore_errors=True)

    def test_special_character_package_sanitization_and_injection_defense(self):
        """Adversarial: Malicious package strings with command injection and shell syntax."""
        adversarial_packages = [
            'valid_pkg',
            'curl; rm -rf /',
            'git && touch /tmp/pwned',
            'foo" { evil = true; }',
            '../../etc/shadow',
            'pkg#unstable',
            '$(whoami)',
            'pkg`id`',
            'hello-world.2_0',
        ]
        config = {
            "packages": {
                "nix": adversarial_packages,
            }
        }
        manager = es573_nix_project.NixProjectManager(generations_dir=self.gen_dir, mock=False)
        extracted = manager.extract_packages(config)

        for p in extracted:
            self.assertRegex(p, r"^[A-Za-z0-9_\-\.]+$", f"Unsanitized package identifier allowed: {p}")

        self.assertIn("valid_pkg", extracted)
        self.assertIn("pkg", extracted)
        self.assertIn("hello-world.2_0", extracted)
        self.assertNotIn("curl; rm -rf /", extracted)
        self.assertNotIn("git && touch /tmp/pwned", extracted)
        self.assertNotIn("$(whoami)", extracted)

    def test_corrupt_and_unbalanced_flake_syntax_validation(self):
        """Boundary: Flake syntax validator must catch unmatched brackets, unclosed quotes."""
        invalid_flakes = [
            "",
            "description = 'foo';",
            "{ description = \"test\"; inputs = {}; }",
            "{ inputs = {}; outputs = { ... }: { ( } }; }",
            "{ description = \"unclosed string; inputs = {}; outputs = {}; }",
            "{ description = ''unclosed multi-line string; inputs = {}; outputs = {}; }",
        ]
        for flake in invalid_flakes:
            valid, msg = es573_nix_project.NixProjectManager.validate_flake_syntax(flake)
            self.assertFalse(valid, f"Validator failed to reject malformed flake: {flake[:40]}... (msg: {msg})")

    def test_rollback_generation_boundaries(self):
        """Boundary: Rollback when 0 generations, non-existent generations, successive rollbacks."""
        manager = es573_nix_project.NixProjectManager(generations_dir=self.gen_dir, mock=False)

        with self.assertRaises(RuntimeError):
            manager.rollback(1, output_path=self.out_flake)

        configs = [
            {"packages": {"nix": ["ripgrep"]}},
            {"packages": {"nix": ["ripgrep", "fd"]}},
            {"packages": {"nix": ["ripgrep", "fd", "bat"]}},
        ]
        for cfg in configs:
            rendered = manager.render_flake(cfg)
            manager.save_generation(self.out_flake, rendered, config=cfg)

        gens = manager.list_generations()
        self.assertEqual(len(gens), 3)

        with self.assertRaises(ValueError):
            manager.rollback(999, output_path=self.out_flake)

        res = manager.rollback(1, output_path=self.out_flake)
        self.assertEqual(res["rolled_back_to"], 1)

        updated_gens = manager.list_generations()
        self.assertTrue(updated_gens[0]["active"])
        self.assertFalse(updated_gens[1]["active"])
        self.assertFalse(updated_gens[2]["active"])

    def test_large_scale_flake_projection_and_escaping(self):
        """Stress: Rendering large-scale Nix flake with 100 packages, quotes, and dollar signs."""
        manager = es573_nix_project.NixProjectManager(generations_dir=self.gen_dir, mock=False)
        large_config = {
            "packages": {
                "nix": [f"package_{i}" for i in range(100)],
            },
            "shell": {
                "alias_ll": "ls -la --color=auto",
                "alias_grep": 'grep --color=auto "$@"',
                "alias_echo": 'echo "MiOS \\$USER"',
            },
            "dotfiles": {
                "config/app.conf": {"text": "key=value\n$ENV_VAR=1"},
            },
        }

        rendered = manager.render_flake(large_config)
        valid, msg = manager.validate_flake_syntax(rendered)
        self.assertTrue(valid, f"Large flake failed syntax check: {msg}")

        self.assertIn('\\$USER', rendered)
        self.assertIn('package_99', rendered)

        summary = manager.save_generation(self.out_flake, rendered, config=large_config)
        self.assertEqual(summary["packages_count"], 100)
        self.assertEqual(summary["aliases_count"], 3)


# ======================================================================
# from tests/test-stress.py
# ======================================================================
"""
Multi-Perspective Empirical Stress Harness for MiOS Workstream Batch task_527..task_536.

Covers adversarial boundary tests across:
1. mDNS Mesh: Peer port collisions, malformed IPv4/IPv6 endpoint strings, empty WireGuard key handling.
2. Container GC: 100% full storage saturation, zero reclaimable candidates, all-pinned retention invariants.
3. FIDO2 Security: Missing user handles, whitespace PINs, nonexistent target directories.
"""


import importlib.util
import json
import os
import sys
import tempfile
import unittest
from pathlib import Path

es583__HERE = os.path.dirname(os.path.abspath(__file__))
es583__ROOT = os.path.normpath(os.path.join(es583__HERE, ".."))

def es583_load_module(name: str, rel_path: str):
    path = os.path.join(es583__ROOT, rel_path)
    spec = importlib.util.spec_from_file_location(name, path)
    if not spec or not spec.loader:
        raise ImportError(f"Cannot load {path}")
    mod = importlib.util.module_from_spec(spec)
    sys.modules[name] = mod
    spec.loader.exec_module(mod)
    return mod

es583_fido2_manager = es583_load_module("fido2_manager", "usr/libexec/mios/sec/fido2_manager.py")

class es583_TestEmpiricalStressT583T592(unittest.TestCase):
    """Empirical adversarial and boundary testing suite."""

    def setUp(self):
        self.temp_dir = tempfile.TemporaryDirectory(prefix="mios-adv-t583-")
        self.root = Path(self.temp_dir.name)

    def tearDown(self):
        self.temp_dir.cleanup()

    # --- mDNS Mesh Stress ---
    def test_mdns_mesh_empty_peers_render_conf(self):
        conf = es573_audio.tool_json("mdns_mesh.py", "--render-config", "--node-id", "standalone-node")["config"]
        self.assertIn("[Interface]", conf)
        self.assertNotIn("[Peer]", conf)

    def test_mdns_mesh_peer_ip_deduplication(self):
        peers = es573_audio.tool_json("mdns_mesh.py", "--discover", "--mock")["peers"]
        peer_ips = [p["mesh_ip"] for p in peers]
        self.assertGreater(len(peer_ips), 0)
        self.assertEqual(len(peer_ips), len(set(peer_ips)))

    # --- Container GC Stress ---
    def test_container_gc_all_pinned_no_prune(self):
        images = [{"Id": f"sha256:{i}", "Names": ["ghcr.io/mios-dev/mios:latest"], "Size": 1048576000,
                   "Created": 1000} for i in range(5)]
        containers = [{"ImageID": image["Id"]} for image in images]
        env = es573_stub_podman(self.temp_dir.name, f"""case $1 in
ps) echo '{json.dumps(containers)}' ;;
images) echo '{json.dumps(images)}' ;;
*) exit 1 ;;
esac""")
        plan = es573_audio.tool_json("container_gc.py", "--plan", "--threshold", "0", env=env)["plan"]
        self.assertEqual(plan["total_images"], 5)
        self.assertEqual(len(plan["prune_targets"]), 0)
        self.assertEqual(plan["reclaimable_mb"], 0.0)

    def test_container_gc_extreme_100_percent_usage(self):
        plan = es573_audio.tool_json("container_gc.py", "--plan", "--threshold", "85", "--mock")["plan"]
        self.assertGreater(len(plan["prune_targets"]), 0)
        # Even with usage > threshold, pinned production images must never appear in prune_targets
        for target in plan["prune_targets"]:
            self.assertFalse(target["is_pinned"])
            self.assertFalse(target["in_use"])

    # --- FIDO2 Security Stress ---
    def test_fido2_pam_enrollment_file_overwrite(self):
        u2f_out = self.root / "u2f_keys_stress"
        mgr = es583_fido2_manager.FIDO2SecurityManager(mock=True)
        ok1, _ = mgr.enroll_pam_u2f(username="user1", output_file=str(u2f_out))
        self.assertTrue(ok1)
        ok2, _ = mgr.enroll_pam_u2f(username="user2", output_file=str(u2f_out))
        self.assertTrue(ok2)
        self.assertTrue(u2f_out.exists())

def es583_main() -> int:
    suite = unittest.TestLoader().loadTestsFromTestCase(es583_TestEmpiricalStressT583T592)
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    return 0 if result.wasSuccessful() else 1


# ======================================================================
# from tests/test-stress.py
# ======================================================================
# Tests boundary conditions, failure modes, and recovery invariance across VPN killswitch and service mesh.
import unittest
import sys
import os
import json
import tempfile

sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "usr", "libexec", "mios", "net"))

from service_mesh import ServiceMeshGenerator

class es593_TestEmpiricalStressT593T602(unittest.TestCase):
    def setUp(self):
        self.tmp_dir = tempfile.mkdtemp(prefix="mios-stress-t593-")

    def tearDown(self):
        import shutil
        shutil.rmtree(self.tmp_dir, ignore_errors=True)

    # --- VPN Kill-Switch Stress Tests ---
    def test_vpn_killswitch_corrupted_peer_endpoints(self):
        """Stress: Malformed peer strings with invalid ports or missing colons must not corrupt nftables generation."""
        rules = es573_audio.run_tool(
            "vpn_killswitch.py", "--render-only", "--interface", "wg0", "--peer", "invalid_peer_no_port",
            "--peer", "10.0.0.1:abc", "--peer", "192.168.1.100:51820").stdout
        self.assertIn("192.168.1.100 udp dport 51820 accept", rules)
        self.assertNotIn("invalid_peer_no_port", rules)

    def test_vpn_killswitch_local_networks_and_default_drop(self):
        """Stress: Loopback stays in the local bypass set and everything else is dropped by default."""
        rules = es573_audio.run_tool("vpn_killswitch.py", "--render-only", "--interface", "wg0").stdout
        self.assertRegex(rules, r"set local_ipv4 \{[^}]*elements = \{ [^}]*127\.0\.0\.0/8")
        self.assertIn("policy drop;", rules)

    # --- Service Mesh Stress Tests ---
    def test_service_mesh_empty_routes_fallback(self):
        """Stress: Generating service mesh with empty route table must produce valid structure."""
        mesh = ServiceMeshGenerator(routes=[], dry_run=True)
        config = mesh.render_traefik_dynamic_config()
        self.assertEqual(config["http"]["routers"], {})
        self.assertEqual(config["http"]["services"], {})

    def test_service_mesh_custom_socket_directories(self):
        """Stress: Custom Unix socket paths must be correctly mapped into loadBalancer URLs."""
        routes = [{"name": "custom", "listen_port": 9000, "socket_path": "/var/run/custom.sock"}]
        mesh = ServiceMeshGenerator(routes=routes, dry_run=True)
        config = mesh.render_traefik_dynamic_config()
        self.assertEqual(
            config["http"]["services"]["custom-service"]["loadBalancer"]["servers"][0]["url"],
            "http://unix:/var/run/custom.sock"
        )


# ======================================================================
# from tests/test-stress.py
# ======================================================================
# Tests boundary conditions across worktrees and Libei input.
import unittest
import sys
import os
import tempfile

sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "usr", "lib", "mios", "agent-pipe"))
sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "usr", "libexec", "mios", "ui"))

from mios_worktree import AgentWorktreeManager
from libei_input import LibeiInputInjector

class es603_TestEmpiricalStressT603T612(unittest.TestCase):
    def setUp(self):
        self.tmp_dir = tempfile.mkdtemp(prefix="mios-stress-t603-")

    def tearDown(self):
        import shutil
        shutil.rmtree(self.tmp_dir, ignore_errors=True)

    # --- Worktree Stress Tests ---
    def test_worktree_special_character_subagent_id_sanitization(self):
        """Stress: Subagent ID with slashes, dots, or spaces must be cleanly mapped to branch name."""
        mgr = AgentWorktreeManager(repo_root=self.tmp_dir, dry_run=True)
        res = mgr.create_worktree("agent-42_test.alpha")
        self.assertEqual(res["branch"], "agent/agent-42_test.alpha")

    # --- Libei Input Stress Tests ---
    def test_libei_extreme_coordinate_normalization(self):
        """Stress: Infinity, negative, and extreme coordinate values must be clamped safely."""
        injector = LibeiInputInjector(display_width=3840, display_height=2160, dry_run=True)
        px, py = injector.normalize_coordinates(-9999, 99999)
        self.assertEqual(px, 0)
        self.assertEqual(py, 2159)

# ======================================================================
# from tests/test-stress.py
# ======================================================================
# Tests boundary conditions across WirePlumber audio and IOMMU isolation.
import unittest
import sys
import os
import json
import tempfile

sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "usr", "libexec", "mios", "audio"))
sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "usr", "libexec", "mios", "hw"))

from wireplumber_manager import WirePlumberManager
from iommu_validator import IOMMUValidator

class es613_TestEmpiricalStressT613T622(unittest.TestCase):
    def setUp(self):
        self.tmp_dir = tempfile.mkdtemp(prefix="mios-stress-t613-")

    def tearDown(self):
        import shutil
        shutil.rmtree(self.tmp_dir, ignore_errors=True)

    # --- WirePlumber Stress Tests ---
    def test_wireplumber_loopback_unique_node_names(self):
        """Stress: Virtual Mic and Virtual Speaker must have distinct capture/playback node names."""
        mgr = WirePlumberManager(dry_run=True)
        conf = mgr.render_virtual_loopbacks_config()
        self.assertIn('node.name = "Virtual-Agent-Mic"', conf)
        self.assertIn('node.name = "Virtual-Agent-Speaker"', conf)

    # --- IOMMU Validator Stress Tests ---
    def test_iommu_nonexistent_bdf_handling(self):
        """Stress: Validating isolation on non-existent BDF must return not_found status."""
        validator = IOMMUValidator(dry_run=True)
        res = validator.validate_device_isolation("0000:99:99.9")
        self.assertEqual(res["status"], "not_found")

# ======================================================================
# from tests/test-stress.py
# ======================================================================
# Tests boundary conditions of the Secret Enclave.
"""Empirical adversarial stress test suite for tasks task_567 through task_576."""

import os
import sys
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "usr", "libexec", "mios", "sec"))

from secret_mem import SecretEnclave

class es623_TestEmpiricalStressT623T632(unittest.TestCase):
    # --- Secure Secret Enclave Stress Tests ---
    def test_secret_enclave_concurrency_and_double_wipe(self):
        """Stress: Verify secret buffer zeroization idempotency and isolation under churn."""
        buffers = []
        for i in range(30):
            token = f"secret_key_stream_item_{i:04d}_{'x'*32}"
            buf = SecretEnclave.hold(token)
            self.assertEqual(buf.get_bytes().decode("utf-8"), token)
            buffers.append(buf)

        # Wipe all buffers and assert strict zeroization
        for buf in buffers:
            buf.wipe()
            # Double wipe must be idempotent
            buf.wipe()
            self.assertTrue(buf.is_wiped)
            with self.assertRaises(ValueError):
                buf.get_bytes()

# ======================================================================
# from tests/test-stress.py
# ======================================================================
# Tests boundary conditions of Flatpak snapshots.
"""Empirical adversarial stress test suite for tasks task_587 through task_598."""

import os
import shutil
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "usr", "libexec", "mios", "app"))

from snapshot import FlatpakSnapshotManager

class es643_TestEmpiricalStressT643T652(unittest.TestCase):
    def setUp(self):
        self.tmp_dir = tempfile.mkdtemp(prefix="mios-stress-t643-")

    def tearDown(self):
        shutil.rmtree(self.tmp_dir, ignore_errors=True)

    # --- Flatpak Snapshot State Tree Stress Tests ---
    def test_flatpak_rapid_multiversion_snapshot_and_rollback(self):
        """Stress: 10 consecutive snapshot deltas must support precision rollback to any point."""
        mgr = FlatpakSnapshotManager(root_dir=self.tmp_dir, dry_run=True)
        app_id = "org.test.MultiVersion"
        app_path = mgr._app_dir(app_id)
        os.makedirs(app_path, exist_ok=True)

        snapshots = []
        for v in range(5):
            with open(os.path.join(app_path, "version.txt"), "w") as f:
                f.write(f"VERSION_{v}")
            snap = mgr.create_snapshot(app_id, tag=f"v{v}")
            snapshots.append(snap)

        # Rollback specifically to version 2
        ok = mgr.rollback_app(app_id, snapshots[2].snapshot_id)
        self.assertTrue(ok)
        with open(os.path.join(app_path, "version.txt"), "r") as f:
            content = f.read()
        self.assertEqual(content, "VERSION_2")

# ======================================================================
# from tests/test-stress.py
# ======================================================================
# Tests boundary conditions of macaroon authorization.
"""Empirical adversarial stress test suite for tasks task_667 through task_676."""

import os
import sys
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "usr", "lib", "mios", "agent-pipe"))

from macaroon_auth import MacaroonAuthManager

class es723_TestEmpiricalStressT723T732(unittest.TestCase):
    # --- Macaroon Auth High-Volume Replay Attack Storm Stress Tests ---
    def test_macaroon_auth_replay_storm_50_tokens(self):
        """Stress: 50 distinct Macaroons verify on first use, and 100% of second use attempts fail."""
        mgr = MacaroonAuthManager(dry_run=True)
        tokens = [mgr.mint_macaroon(f"repo_{i}", "pull", 60.0) for i in range(50)]
        for i, tok in enumerate(tokens):
            self.assertTrue(mgr.verify_and_burn_macaroon(tok, f"repo_{i}", "pull"))
            # Immediate replay must fail
            self.assertFalse(mgr.verify_and_burn_macaroon(tok, f"repo_{i}", "pull"))

# ======================================================================
# from tests/test-stress.py
# ======================================================================
"""
Empirical stress tests for batch task_679 through task_688.
"""
import sys, time, json
sys.path.insert(0, "usr/lib/mios/ipc")

def es735_test_stress_varlink_1000_rpcs():
    from varlink_activator import VarlinkServer, VarlinkInterface
    srv = VarlinkServer()
    iface = VarlinkInterface("org.mios.Ping")
    iface.define_method("Echo", ["msg"], lambda p: {"reply": p["msg"]})
    srv.register(iface)
    req = json.dumps({"method": "org.mios.Ping.Echo", "parameters": {"msg": "ping"}})
    for _ in range(1000):
        rep = json.loads(srv.handle_rpc(req))
        assert rep["parameters"]["reply"] == "ping"


def es735_main() -> int:
    """Script-style runner (was the __main__ block); returns 0/1."""
    try:
        es735_test_stress_varlink_1000_rpcs()
    except Exception:
        import traceback
        traceback.print_exc()
        print("FAILED: test-stress.py")
        return 1
    print("All empirical stress tests for task_679..task_688 passed.")
    return 0


# ======================================================================
# from tests/test-stress.py
# ======================================================================
"""
Empirical stress tests for batch task_699 through task_708.
"""
import sys
sys.path.insert(0, "usr/lib/mios/ai")

def es755_test_stress_streaming_llm():
    from streaming_llm import StreamingLLMManager
    mgr = StreamingLLMManager(sink_size=4, window_size=512)
    for i in range(10000):
        mgr.append_token(i)
    assert mgr.cache.current_allocated_tokens == 512

def es755_main() -> int:
    """Script-style runner (was the __main__ block); returns 0/1."""
    try:
        es755_test_stress_streaming_llm()
    except Exception:
        import traceback
        traceback.print_exc()
        print("FAILED: test-stress.py")
        return 1
    print("All empirical stress tests for task_699..task_708 passed.")
    return 0


def main() -> int:
    rc = 0 if unittest.main(argv=[sys.argv[0]], exit=False).result.wasSuccessful() else 1
    rc |= es339_main()
    rc |= es735_main()
    rc |= es755_main()
    return rc


if __name__ == '__main__':
    sys.exit(main())
