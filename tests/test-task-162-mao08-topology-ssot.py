#!/usr/bin/env python3
# AI-hint: Two-sided verification suite for task_162 (MAO-08: SSOT fan-out topology and debate protocol selector, never hardcoded).
# AI-doc: usr/share/doc/mios/manual/routing.md
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/topology_selector.py, usr/lib/mios/agent-pipe/mios_topology_selector.py, usr/share/mios/mios.toml
"""Two-sided unit test suite for task_162 (MAO-08 SSOT fan-out topology & debate protocol).

Positive controls:
- Star, ring, mesh, and tree topologies selected from SSOT TOML / dict.
- single_pass, critique, debate, and deliberative protocols with bounded rounds.
- 3-layer MiOS SSOT precedence (vendor < host < user), including empty-string non-override.
- [agent_pipe.council] precedence over [council], matching kernel/config.py.
- Real repo usr/share/mios/mios.toml structural audit and shim re-export parity.

Negative controls (fail-closed):
- Hardcoded fallback bypass rejected (HardcodedFallbackError).
- Missing SSOT sections, missing keys, empty files, or unconfigured repo mios.toml fail closed.
- Unknown topologies and unknown debate protocols fail closed.
- Invalid round bounds (negative, bool, float, string, > max_critique_rounds, > safety ceiling,
  single_pass with rounds > 0, multi-round protocol with rounds == 0) fail closed.
- Invalid execution-plan participants and malformed TOML fail closed.
"""

from __future__ import annotations

import pathlib
import sys
import tempfile
import unittest

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
AGENT_PIPE_DIR = REPO_ROOT / "usr" / "lib" / "mios" / "agent-pipe"
if str(AGENT_PIPE_DIR) not in sys.path:
    sys.path.insert(0, str(AGENT_PIPE_DIR))

from mios_pipe.routing import topology_selector as ts
import mios_topology_selector as ts_shim


def _write_toml(directory: pathlib.Path, name: str, content: str) -> pathlib.Path:
    path = directory / name
    path.write_text(content, encoding="utf-8")
    return path


class TestMAO08PositiveControls(unittest.TestCase):
    """Positive controls verifying valid SSOT selection and execution planning."""

    def test_star_single_pass_from_agent_pipe_council_toml(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            p = _write_toml(
                pathlib.Path(tmp),
                "mios.toml",
                """
[agent_pipe.council]
fanout_topology = "star"
debate_protocol = "single_pass"
critique_rounds = 0
max_critique_rounds = 4
""",
            )
            sel = ts.select_from_toml_files([("vendor", p)])
            self.assertEqual(sel.topology, ts.FanoutTopology.STAR)
            self.assertEqual(sel.debate_protocol, ts.DebateProtocol.SINGLE_PASS)
            self.assertEqual(sel.critique_rounds, 0)
            self.assertEqual(sel.max_critique_rounds, 4)
            self.assertEqual(sel.total_rounds, 1)
            self.assertEqual(sel.source_section, "agent_pipe.council")
            self.assertEqual(sel.source_layer, "vendor")

            plan = ts.build_execution_plan(sel, ["lane_a", "lane_b", "lane_c"])
            self.assertEqual(len(plan.rounds), 1)
            self.assertEqual(plan.rounds[0].phase, "proposal")
            # Star: 3 fanout + 3 fanin = 6 edges
            self.assertEqual(len(plan.rounds[0].edges), 6)
            self.assertEqual(plan.total_edges, 6)

    def test_ring_debate_with_critique_rounds_from_council_section(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            p = _write_toml(
                pathlib.Path(tmp),
                "profile.toml",
                """
[council]
topology = "ring"
debate_protocol = "debate"
critique_rounds = 2
max_critique_rounds = 5
""",
            )
            sel = ts.select_from_toml_files([("host", p)])
            self.assertEqual(sel.topology, ts.FanoutTopology.RING)
            self.assertEqual(sel.debate_protocol, ts.DebateProtocol.DEBATE)
            self.assertEqual(sel.critique_rounds, 2)
            self.assertEqual(sel.total_rounds, 3)
            self.assertEqual(sel.source_section, "council")

            plan = ts.build_execution_plan(sel, ["coder", "auditor", "architect"])
            self.assertEqual(len(plan.rounds), 3)
            self.assertEqual(
                [r.phase for r in plan.rounds],
                ["proposal", "debate_round_1", "debate_round_2"],
            )
            # Ring over 3 participants: 3 directed hops per round * 3 rounds = 9 edges
            for rnd in plan.rounds:
                self.assertEqual(
                    [(e.sender, e.receiver) for e in rnd.edges],
                    [("coder", "auditor"), ("auditor", "architect"), ("architect", "coder")],
                )
            self.assertEqual(plan.total_edges, 9)

    def test_mesh_critique_and_tree_deliberative(self) -> None:
        mesh_sel = ts.select_from_ssot_dict(
            {
                "agent_pipe": {
                    "council": {
                        "fanout_topology": "mesh",
                        "debate_protocol": "critique",
                        "critique_rounds": 3,
                    }
                }
            },
            source_layer="user",
        )
        self.assertEqual(mesh_sel.topology, ts.FanoutTopology.MESH)
        self.assertEqual(mesh_sel.debate_protocol, ts.DebateProtocol.CRITIQUE)
        self.assertEqual(mesh_sel.total_rounds, 4)
        mesh_plan = ts.build_execution_plan(mesh_sel, ["a", "b", "c"])
        # All-to-all over 3 peers = 6 directed edges per round * 4 rounds = 24
        self.assertEqual(mesh_plan.total_edges, 24)

        tree_sel = ts.select_from_ssot_dict(
            {
                "council": {
                    "topology": "tree",
                    "debate_protocol": "deliberative",
                    "critique_rounds": 1,
                    "max_critique_rounds": 2,
                }
            }
        )
        self.assertEqual(tree_sel.topology, ts.FanoutTopology.TREE)
        self.assertEqual(tree_sel.debate_protocol, ts.DebateProtocol.DELIBERATIVE)
        tree_plan = ts.build_execution_plan(tree_sel, ["root", "left", "right"])
        self.assertEqual(len(tree_plan.rounds), 2)
        self.assertEqual(tree_sel.to_dict()["topology"], "tree")

    def test_three_layer_ssot_precedence_and_empty_string_non_override(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            vendor = _write_toml(
                root,
                "vendor.toml",
                """
[agent_pipe.council]
fanout_topology = "star"
debate_protocol = "critique"
critique_rounds = 1
max_critique_rounds = 4
""",
            )
            host = _write_toml(
                root,
                "host.toml",
                """
[agent_pipe.council]
fanout_topology = "ring"
critique_rounds = 2
""",
            )
            user = _write_toml(
                root,
                "user.toml",
                """
[agent_pipe.council]
fanout_topology = ""
debate_protocol = "debate"
""",
            )
            missing_optional = root / "nonexistent-override.toml"

            sel = ts.select_from_toml_files(
                [
                    ("vendor", vendor),
                    ("host", host),
                    ("user", user),
                    ("optional", missing_optional),
                ]
            )
            # Empty string in user MUST NOT clobber host's "ring"
            self.assertEqual(sel.topology, ts.FanoutTopology.RING)
            self.assertEqual(sel.debate_protocol, ts.DebateProtocol.DEBATE)
            self.assertEqual(sel.critique_rounds, 2)
            self.assertEqual(sel.max_critique_rounds, 4)
            self.assertEqual(sel.key_provenance["fanout_topology"], "host")
            self.assertEqual(sel.key_provenance["debate_protocol"], "user")
            self.assertEqual(sel.key_provenance["max_critique_rounds"], "vendor")

    def test_agent_pipe_council_takes_precedence_over_top_level_council(self) -> None:
        sel = ts.select_from_ssot_dict(
            {
                "council": {
                    "fanout_topology": "star",
                    "debate_protocol": "single_pass",
                    "critique_rounds": 0,
                },
                "agent_pipe": {
                    "council": {
                        "fanout_topology": "ring",
                        "debate_protocol": "debate",
                        "critique_rounds": 2,
                    }
                },
            }
        )
        self.assertEqual(sel.source_section, "agent_pipe.council")
        self.assertEqual(sel.topology, ts.FanoutTopology.RING)
        self.assertEqual(sel.debate_protocol, ts.DebateProtocol.DEBATE)

    def test_real_repo_mios_toml_audit_and_shim_parity(self) -> None:
        mios_toml = REPO_ROOT / "usr" / "share" / "mios" / "mios.toml"
        self.assertTrue(mios_toml.is_file(), f"Missing SSOT file: {mios_toml}")
        report = ts.audit_ssot_source(mios_toml)
        self.assertEqual(report["section"], "agent_pipe.council")
        self.assertIn("diversity_gate", report["existing_keys"])
        self.assertIn("aggregator_bypass", report["existing_keys"])
        # Shim exports the exact same API objects
        self.assertIs(ts_shim.FanoutTopology, ts.FanoutTopology)
        self.assertIs(ts_shim.select_from_ssot_dict, ts.select_from_ssot_dict)
        self.assertIs(ts_shim.HardcodedFallbackError, ts.HardcodedFallbackError)


class TestMAO08NegativeControls(unittest.TestCase):
    """Fail-closed negative controls: no hardcoded fallback, no invalid config."""

    def test_hardcoded_fallback_bypass_is_rejected(self) -> None:
        valid_ssot = {
            "agent_pipe": {
                "council": {
                    "fanout_topology": "star",
                    "debate_protocol": "single_pass",
                    "critique_rounds": 0,
                }
            }
        }
        with self.assertRaises(ts.HardcodedFallbackError):
            ts.select_from_ssot_dict(valid_ssot, allow_fallback=True)

        with tempfile.TemporaryDirectory() as tmp:
            p = _write_toml(
                pathlib.Path(tmp),
                "mios.toml",
                "[council]\ntopology='star'\ndebate_protocol='single_pass'\ncritique_rounds=0\n",
            )
            with self.assertRaises(ts.HardcodedFallbackError):
                ts.select_from_toml_files([p], allow_fallback=True)

    def test_missing_ssot_sections_and_keys_fail_closed(self) -> None:
        # Empty dict / missing section
        with self.assertRaises(ts.MissingTopologyConfigError):
            ts.select_from_ssot_dict({})
        with self.assertRaises(ts.MissingTopologyConfigError):
            ts.select_from_ssot_dict({"dispatch": {"mode": "council"}})

        # Missing topology
        with self.assertRaises(ts.MissingTopologyConfigError):
            ts.select_from_ssot_dict(
                {"council": {"debate_protocol": "debate", "critique_rounds": 2}}
            )

        # Missing debate_protocol
        with self.assertRaises(ts.MissingTopologyConfigError):
            ts.select_from_ssot_dict(
                {"council": {"fanout_topology": "star", "critique_rounds": 0}}
            )

        # Missing critique_rounds
        with self.assertRaises(ts.MissingTopologyConfigError):
            ts.select_from_ssot_dict(
                {"council": {"fanout_topology": "ring", "debate_protocol": "debate"}}
            )

        # Current repo mios.toml (lacking MAO-08 keys) MUST fail closed rather than hardcode
        mios_toml = REPO_ROOT / "usr" / "share" / "mios" / "mios.toml"
        report = ts.audit_ssot_source(mios_toml)
        if not report["mao08_ready"]:
            with self.assertRaises(ts.MissingTopologyConfigError):
                ts.select_from_toml_files([("vendor", mios_toml)])

    def test_unknown_topology_fails_closed(self) -> None:
        for bad_topology in ("hypercube", "gossip_random", "broadcast", 42):
            with self.subTest(bad_topology=bad_topology):
                with self.assertRaises(ts.UnknownTopologyError):
                    ts.select_from_ssot_dict(
                        {
                            "council": {
                                "fanout_topology": bad_topology,
                                "debate_protocol": "debate",
                                "critique_rounds": 1,
                            }
                        }
                    )

    def test_unknown_debate_protocol_fails_closed(self) -> None:
        for bad_protocol in ("free_for_all", "majority_guess", "oracle", 99):
            with self.subTest(bad_protocol=bad_protocol):
                with self.assertRaises(ts.UnknownDebateProtocolError):
                    ts.select_from_ssot_dict(
                        {
                            "council": {
                                "fanout_topology": "star",
                                "debate_protocol": bad_protocol,
                                "critique_rounds": 1,
                            }
                        }
                    )

    def test_invalid_round_bounds_fail_closed(self) -> None:
        bad_cases = [
            # Negative rounds
            ("debate", -1, 4),
            # Boolean disguised as int
            ("debate", True, 4),
            ("single_pass", False, 4),
            # Non-int types
            ("debate", "2", 4),
            ("debate", 1.5, 4),
            # Exceeds configured max_critique_rounds
            ("debate", 5, 3),
            # Exceeds hard safety ceiling
            ("debate", ts.MAX_ALLOWED_ROUNDS + 1, ts.MAX_ALLOWED_ROUNDS + 1),
            # Protocol mismatch: single_pass with > 0 rounds
            ("single_pass", 1, 4),
            # Protocol mismatch: multi-round protocol with 0 rounds
            ("debate", 0, 4),
            ("critique", 0, 4),
            ("deliberative", 0, 4),
        ]
        for protocol, rounds, max_rounds in bad_cases:
            with self.subTest(protocol=protocol, rounds=rounds, max_rounds=max_rounds):
                with self.assertRaises(ts.InvalidRoundBoundsError):
                    ts.select_from_ssot_dict(
                        {
                            "council": {
                                "fanout_topology": "ring",
                                "debate_protocol": protocol,
                                "critique_rounds": rounds,
                                "max_critique_rounds": max_rounds,
                            }
                        }
                    )

    def test_invalid_participants_and_malformed_toml_fail_closed(self) -> None:
        ring_sel = ts.select_from_ssot_dict(
            {
                "council": {
                    "fanout_topology": "ring",
                    "debate_protocol": "debate",
                    "critique_rounds": 1,
                }
            }
        )
        # Empty participants
        with self.assertRaises(ts.TopologySSOTError):
            ts.build_execution_plan(ring_sel, [])
        # Duplicate participants
        with self.assertRaises(ts.TopologySSOTError):
            ts.build_execution_plan(ring_sel, ["a", "a"])
        # Ring with < 2 participants
        with self.assertRaises(ts.TopologySSOTError):
            ts.build_execution_plan(ring_sel, ["solo"])

        # All-missing paths
        with self.assertRaises(ts.MissingTopologyConfigError):
            ts.select_from_toml_files(["/nonexistent/path/mios.toml"])

        # Malformed TOML
        with tempfile.TemporaryDirectory() as tmp:
            bad = _write_toml(pathlib.Path(tmp), "broken.toml", "[council\ntopology = ")
            with self.assertRaises(ts.TopologySSOTError):
                ts.select_from_toml_files([bad])


if __name__ == "__main__":
    unittest.main(verbosity=2)
