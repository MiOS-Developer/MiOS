#!/usr/bin/env python3
# AI-hint: Two-sided unittest suite for task_156 (MAO-02 model-gated structured deliberation with persisted Decision Packet).
# AI-related: usr/lib/mios/agent-pipe/mios_deliberate.py, usr/share/mios/mios.toml
"""Two-sided verification tests for task_156 (MAO-02 Decision Packet contract)."""

from __future__ import annotations

import copy
import json
import sys
import tempfile
import unittest
from pathlib import Path

_REPO_ROOT = Path(__file__).resolve().parents[1]
_AGENT_PIPE_DIR = _REPO_ROOT / "usr" / "lib" / "mios" / "agent-pipe"
_MIOS_TOML = _REPO_ROOT / "usr" / "share" / "mios" / "mios.toml"

if str(_AGENT_PIPE_DIR) not in sys.path:
    sys.path.insert(0, str(_AGENT_PIPE_DIR))

from mios_deliberate import (
    Archetype,
    DCISession,
    DECISION_PACKET_SCHEMA,
    DECISION_PACKET_SCHEMA_VERSION,
    DecisionPacketStore,
    DecisionPacketValidationError,
    ModelGatePolicy,
    build_persisted_decision_packet,
    compute_packet_digest,
    evaluate_deliberation_gate,
    load_deliberation_policy_from_toml,
    validate_decision_packet,
)


def _make_valid_packet(
    policy: ModelGatePolicy | None = None,
    *,
    packet_id: str = "dp-task156-001",
    topic: str = "Approve staged kernel UKI rollout",
) -> dict:
    pol = policy or ModelGatePolicy(
        enabled=True,
        trigger_threshold=0.70,
        min_quorum=2,
        min_consensus_score=0.50,
        allowed_gate_models=("mios-agent", "mios-heavy"),
    )
    gate = evaluate_deliberation_gate(
        pol,
        gate_model="mios-agent",
        trigger_score=0.84,
        reason="High-impact boot chain change exceeded deliberation threshold.",
    )
    session = DCISession(topic=topic, session_id="sess-task156-001")
    dci_packet = session.run()
    # Ensure consensus_score meets policy floor (0.50) via deterministic concession count
    dci_packet.consensus_score = 0.75
    return build_persisted_decision_packet(
        dci_packet,
        topic=topic,
        gate_result=gate,
        rationale="All 4 archetypes converged after Challenger conceded on rollback evidence.",
        participants=[a.value for a in Archetype],
        concessions=len(session.concessions),
        required_quorum=pol.min_quorum,
        task_id="task_156",
        deliberation_models=["mios-agent"],
        endpoint_ref="MIOS_AI_ENDPOINT",
        config_source="usr/share/mios/mios.toml",
        packet_id=packet_id,
        created_at="2026-12-14T05:15:00Z",
        policy=pol,
    )


class TestTask156MAO02DecisionPacketPositive(unittest.TestCase):
    """Positive controls: model-gated thresholds, provenance, schema, and atomic persistence."""

    def test_toml_policy_loading(self) -> None:
        policy = load_deliberation_policy_from_toml(_MIOS_TOML)
        self.assertIsInstance(policy, ModelGatePolicy)
        self.assertFalse(policy.enabled)
        self.assertEqual(policy.min_quorum, 2)
        self.assertAlmostEqual(policy.min_consensus_score, 0.5)
        self.assertAlmostEqual(policy.trigger_threshold, 0.7)

    def test_model_gate_threshold_evaluation(self) -> None:
        policy = ModelGatePolicy(
            enabled=True,
            trigger_threshold=0.70,
            min_quorum=2,
            min_consensus_score=0.50,
            allowed_gate_models=("mios-agent",),
        )
        below = evaluate_deliberation_gate(
            policy,
            gate_model="mios-agent",
            trigger_score=0.69,
            reason="Routine low-risk query below threshold.",
        )
        self.assertFalse(below.should_deliberate)

        at_edge = evaluate_deliberation_gate(
            policy,
            gate_model="mios-agent",
            trigger_score=0.70,
            reason="Score meets exact deliberation threshold.",
        )
        self.assertTrue(at_edge.should_deliberate)

        disabled_policy = ModelGatePolicy(enabled=False, trigger_threshold=0.70)
        disabled = evaluate_deliberation_gate(
            disabled_policy,
            gate_model="mios-agent",
            trigger_score=0.95,
            reason="High score but DCI flow disabled in SSOT.",
        )
        self.assertFalse(disabled.should_deliberate)

    def test_schema_openai_strict_contract(self) -> None:
        self.assertEqual(DECISION_PACKET_SCHEMA["type"], "object")
        self.assertFalse(DECISION_PACKET_SCHEMA["additionalProperties"])
        for nested in ("gate_decision", "quorum", "provenance"):
            sub = DECISION_PACKET_SCHEMA["properties"][nested]
            self.assertEqual(sub["type"], "object")
            self.assertFalse(sub["additionalProperties"])
            self.assertTrue(sub["required"])

    def test_persist_reload_and_provenance_integrity(self) -> None:
        policy = ModelGatePolicy(
            enabled=True,
            trigger_threshold=0.70,
            min_quorum=2,
            min_consensus_score=0.50,
            allowed_gate_models=("mios-agent",),
        )
        packet = _make_valid_packet(policy)
        self.assertEqual(packet["schema_version"], DECISION_PACKET_SCHEMA_VERSION)
        self.assertEqual(packet["provenance"]["task_id"], "task_156")
        self.assertEqual(packet["provenance"]["endpoint_ref"], "MIOS_AI_ENDPOINT")
        self.assertEqual(packet["provenance"]["config_source"], "usr/share/mios/mios.toml")
        self.assertEqual(packet["provenance"]["deliberation_models"], ["mios-agent"])
        self.assertEqual(packet["integrity_sha256"], compute_packet_digest(packet))

        with tempfile.TemporaryDirectory() as tmpdir:
            store = DecisionPacketStore(tmpdir, policy=policy)
            dest = store.persist(packet)
            self.assertTrue(dest.is_file())
            self.assertEqual(store.list_packets(), ["dp-task156-001"])

            reloaded = store.load("dp-task156-001")
            self.assertEqual(reloaded, packet)


class TestTask156MAO02DecisionPacketNegative(unittest.TestCase):
    """Fail-closed negative controls: missing rationale/quorum, ungated bypass, corrupt packet."""

    def test_missing_or_blank_rationale_fails_closed(self) -> None:
        packet = _make_valid_packet()
        missing = copy.deepcopy(packet)
        del missing["rationale"]
        with self.assertRaises(DecisionPacketValidationError) as ctx:
            validate_decision_packet(missing, verify_integrity=False)
        self.assertEqual(ctx.exception.code, "missing_rationale")

        blank = copy.deepcopy(packet)
        blank["rationale"] = "   "
        blank["integrity_sha256"] = compute_packet_digest(blank)
        with self.assertRaises(DecisionPacketValidationError) as ctx2:
            validate_decision_packet(blank, verify_integrity=True)
        self.assertEqual(ctx2.exception.code, "missing_rationale")

        blank_gate_reason = copy.deepcopy(packet)
        blank_gate_reason["gate_decision"]["reason"] = ""
        blank_gate_reason["integrity_sha256"] = compute_packet_digest(blank_gate_reason)
        with self.assertRaises(DecisionPacketValidationError) as ctx3:
            validate_decision_packet(blank_gate_reason, verify_integrity=True)
        self.assertEqual(ctx3.exception.code, "missing_rationale")

    def test_quorum_unmet_fails_closed(self) -> None:
        packet = _make_valid_packet()

        # Missing quorum object
        no_quorum = copy.deepcopy(packet)
        del no_quorum["quorum"]
        with self.assertRaises(DecisionPacketValidationError) as ctx:
            validate_decision_packet(no_quorum, verify_integrity=False)
        self.assertEqual(ctx.exception.code, "quorum_unmet")

        # Participating below required
        low_quorum = copy.deepcopy(packet)
        low_quorum["quorum"] = {
            "required": 3,
            "participating": 2,
            "participants": ["Framer", "Integrator"],
            "concessions": 1,
        }
        low_quorum["integrity_sha256"] = compute_packet_digest(low_quorum)
        with self.assertRaises(DecisionPacketValidationError) as ctx2:
            validate_decision_packet(low_quorum, verify_integrity=True)
        self.assertEqual(ctx2.exception.code, "quorum_unmet")

        # Duplicate participants faking quorum count
        dup_quorum = copy.deepcopy(packet)
        dup_quorum["quorum"] = {
            "required": 2,
            "participating": 2,
            "participants": ["Framer", "Framer"],
            "concessions": 1,
        }
        dup_quorum["integrity_sha256"] = compute_packet_digest(dup_quorum)
        with self.assertRaises(DecisionPacketValidationError) as ctx3:
            validate_decision_packet(dup_quorum, verify_integrity=True)
        self.assertEqual(ctx3.exception.code, "quorum_unmet")

        # Consensus score below policy floor
        pol = ModelGatePolicy(enabled=True, trigger_threshold=0.70, min_quorum=2, min_consensus_score=0.80)
        with self.assertRaises(DecisionPacketValidationError) as ctx4:
            validate_decision_packet(packet, policy=pol, verify_integrity=True)
        self.assertEqual(ctx4.exception.code, "quorum_unmet")

    def test_ungated_model_bypass_fails_closed(self) -> None:
        policy = ModelGatePolicy(
            enabled=True,
            trigger_threshold=0.70,
            min_quorum=2,
            min_consensus_score=0.50,
            allowed_gate_models=("mios-agent",),
        )
        # Explicit bypass flag rejected
        with self.assertRaises(DecisionPacketValidationError) as ctx:
            evaluate_deliberation_gate(
                policy,
                gate_model="mios-agent",
                trigger_score=0.90,
                reason="Attempting bypass.",
                bypass_requested=True,
            )
        self.assertEqual(ctx.exception.code, "ungated_model_bypass")

        # Disallowed gate model rejected
        with self.assertRaises(DecisionPacketValidationError) as ctx2:
            evaluate_deliberation_gate(
                policy,
                gate_model="rogue-unapproved-model",
                trigger_score=0.90,
                reason="Unauthorized model.",
            )
        self.assertEqual(ctx2.exception.code, "ungated_model_bypass")

        # Cannot build packet when gate returned should_deliberate=False
        denied_gate = evaluate_deliberation_gate(
            policy,
            gate_model="mios-agent",
            trigger_score=0.40,
            reason="Below threshold.",
        )
        session = DCISession(topic="Low risk edit", session_id="sess-low")
        dci_packet = session.run()
        with self.assertRaises(DecisionPacketValidationError) as ctx3:
            build_persisted_decision_packet(
                dci_packet,
                topic="Low risk edit",
                gate_result=denied_gate,
                rationale="Trying to force persistence despite gate denial.",
                participants=["Framer", "Integrator"],
                concessions=1,
                policy=policy,
            )
        self.assertEqual(ctx3.exception.code, "ungated_model_bypass")

        # Forged packet with gated=False or trigger_score < threshold rejected even with valid digest
        forged = _make_valid_packet(policy)
        forged["gate_decision"]["gated"] = False
        forged["integrity_sha256"] = compute_packet_digest(forged)
        with self.assertRaises(DecisionPacketValidationError) as ctx4:
            validate_decision_packet(forged, policy=policy, verify_integrity=True)
        self.assertEqual(ctx4.exception.code, "ungated_model_bypass")

        below_thresh = _make_valid_packet(policy)
        below_thresh["gate_decision"]["trigger_score"] = 0.50
        below_thresh["integrity_sha256"] = compute_packet_digest(below_thresh)
        with self.assertRaises(DecisionPacketValidationError) as ctx5:
            validate_decision_packet(below_thresh, policy=policy, verify_integrity=True)
        self.assertEqual(ctx5.exception.code, "ungated_model_bypass")

    def test_corrupt_and_tampered_packet_fails_closed(self) -> None:
        packet = _make_valid_packet()
        with tempfile.TemporaryDirectory() as tmpdir:
            store = DecisionPacketStore(tmpdir)
            dest = store.persist(packet)

            # Tamper with persisted JSON content without updating integrity_sha256
            tampered = json.loads(dest.read_text(encoding="utf-8"))
            tampered["chosen_actions"] = ["Unauthorized tampered action"]
            dest.write_text(json.dumps(tampered), encoding="utf-8")
            with self.assertRaises(DecisionPacketValidationError) as ctx:
                store.load("dp-task156-001")
            self.assertEqual(ctx.exception.code, "corrupt_packet")

            # Truncated / invalid JSON on disk
            dest.write_text("{corrupt-json", encoding="utf-8")
            with self.assertRaises(DecisionPacketValidationError) as ctx2:
                store.load("dp-task156-001")
            self.assertEqual(ctx2.exception.code, "corrupt_packet")

            # Non-object JSON on disk
            dest.write_text("[]", encoding="utf-8")
            with self.assertRaises(DecisionPacketValidationError) as ctx3:
                store.load("dp-task156-001")
            self.assertEqual(ctx3.exception.code, "corrupt_packet")

    def test_provenance_and_law5_endpoint_fails_closed(self) -> None:
        packet = _make_valid_packet()
        cloud_ep = copy.deepcopy(packet)
        cloud_ep["provenance"]["endpoint_ref"] = "https://api.openai.com/v1/chat/completions"
        cloud_ep["integrity_sha256"] = compute_packet_digest(cloud_ep)
        with self.assertRaises(DecisionPacketValidationError) as ctx:
            validate_decision_packet(cloud_ep, verify_integrity=True)
        self.assertEqual(ctx.exception.code, "provenance_incomplete")

        no_models = copy.deepcopy(packet)
        no_models["provenance"]["deliberation_models"] = []
        no_models["integrity_sha256"] = compute_packet_digest(no_models)
        with self.assertRaises(DecisionPacketValidationError) as ctx2:
            validate_decision_packet(no_models, verify_integrity=True)
        self.assertEqual(ctx2.exception.code, "provenance_incomplete")

    def test_extra_fields_and_path_traversal_fail_closed(self) -> None:
        packet = _make_valid_packet()
        extra = copy.deepcopy(packet)
        extra["unexpected_field"] = "injected"
        with self.assertRaises(DecisionPacketValidationError) as ctx:
            validate_decision_packet(extra, verify_integrity=False)
        self.assertEqual(ctx.exception.code, "schema_violation")

        with tempfile.TemporaryDirectory() as tmpdir:
            store = DecisionPacketStore(tmpdir)
            with self.assertRaises(DecisionPacketValidationError) as ctx2:
                store.load("../escape")
            self.assertEqual(ctx2.exception.code, "schema_violation")


if __name__ == "__main__":
    unittest.main(verbosity=2)
