# AI-hint: MiOS system and orchestration module providing mios deliberate capabilities, MAO-02 model-gated deliberation, and persisted Decision Packet validation.
# AI-functions: to_dict, to_json, __init__, run, _has_consensus, _build_packet, _default_responder, Act, Archetype, Move, DecisionPacket, DCISession, ModelGatePolicy, ModelGateResult, DecisionPacketValidationError, evaluate_deliberation_gate, compute_packet_digest, validate_decision_packet, build_persisted_decision_packet, load_deliberation_policy_from_toml, DecisionPacketStore

"""
mios_deliberate.py — task_285 MAO-02
Deliberative Collective Intelligence (DCI) — 4-archetype deliberation council
with typed interaction grammar and Decision Packet output.

Archetypes: Framer | Explorer | Challenger | Integrator
Grammar acts: propose | challenge | evidence | reframe | synthesize | concede

Decision Packet schema:
  {
    "chosen_actions": [...],
    "residual_objections": [...],
    "reopen_conditions": [...],
    "round_count": N,
    "consensus_score": 0.0..1.0
  }
"""
from __future__ import annotations

import json
import logging
import time
import uuid
from dataclasses import dataclass, field
from enum import Enum
from typing import Any

log = logging.getLogger(__name__)

class Act(str, Enum):
    PROPOSE   = "propose"
    CHALLENGE = "challenge"
    EVIDENCE  = "evidence"
    REFRAME   = "reframe"
    SYNTHESIZE = "synthesize"
    CONCEDE   = "concede"

class Archetype(str, Enum):
    FRAMER     = "Framer"
    EXPLORER   = "Explorer"
    CHALLENGER = "Challenger"
    INTEGRATOR = "Integrator"

@dataclass
class Move:
    """Single deliberation move from an archetype agent."""
    archetype: Archetype
    act:       Act
    content:   str
    timestamp: float = field(default_factory=time.monotonic)

@dataclass
class DecisionPacket:
    """Final output of a DCI deliberation session."""
    session_id:          str
    chosen_actions:      list[str]
    residual_objections: list[str]
    reopen_conditions:   list[str]
    round_count:         int
    consensus_score:     float   # 0.0 .. 1.0

    def to_dict(self) -> dict[str, Any]:
        return {
            "session_id":          self.session_id,
            "chosen_actions":      self.chosen_actions,
            "residual_objections": self.residual_objections,
            "reopen_conditions":   self.reopen_conditions,
            "round_count":         self.round_count,
            "consensus_score":     self.consensus_score,
        }

    def to_json(self) -> str:
        return json.dumps(self.to_dict(), indent=2)

class DCISession:
    """
    Orchestrates a single DCI deliberation session.

    In production each archetype is backed by an LLM call; in unit-test mode
    the caller provides a `responder` callable that returns (act, content)
    tuples per archetype so tests run without a live inference engine.
    """
    MAX_ROUNDS = 8

    def __init__(self, topic: str,
                 responder=None,
                 session_id: str | None = None) -> None:
        self.topic      = topic
        self.session_id = session_id or str(uuid.uuid4())
        self._responder = responder or _default_responder
        self.moves:     list[Move] = []
        self.concessions: set[Archetype] = set()

    # ------------------------------------------------------------------
    def run(self) -> DecisionPacket:
        """Execute up to MAX_ROUNDS of deliberation and return a Decision Packet."""
        sequence = [
            Archetype.FRAMER,
            Archetype.EXPLORER,
            Archetype.CHALLENGER,
            Archetype.INTEGRATOR,
        ]
        for round_i in range(self.MAX_ROUNDS):
            for archetype in sequence:
                act, content = self._responder(
                    archetype, self.moves, self.topic)
                move = Move(archetype=archetype, act=Act(act), content=content)
                self.moves.append(move)
                log.debug("DCI round=%d %s:%s", round_i, archetype, act)
                if Act(act) == Act.CONCEDE:
                    self.concessions.add(archetype)

            if self._has_consensus():
                log.info("DCI: consensus reached at round %d", round_i + 1)
                break

        return self._build_packet(round_count=round_i + 1)

    # ------------------------------------------------------------------
    def _has_consensus(self) -> bool:
        """
        Consensus = Integrator issued SYNTHESIZE and fewer than 2 archetypes
        have outstanding CHALLENGE moves without a subsequent CONCEDE.
        """
        challenger_conceded = Archetype.CHALLENGER in self.concessions
        integrator_synthesized = any(
            m.archetype == Archetype.INTEGRATOR and m.act == Act.SYNTHESIZE
            for m in self.moves)
        return integrator_synthesized and challenger_conceded

    def _build_packet(self, round_count: int) -> DecisionPacket:
        proposals   = [m.content for m in self.moves if m.act == Act.PROPOSE]
        synthesized = [m.content for m in self.moves if m.act == Act.SYNTHESIZE]
        challenges  = [m.content for m in self.moves
                       if m.act == Act.CHALLENGE
                       and m.archetype not in self.concessions]
        concede_count = len(self.concessions)
        consensus_score = min(1.0, concede_count / max(1, len([
            Archetype.FRAMER, Archetype.EXPLORER,
            Archetype.CHALLENGER, Archetype.INTEGRATOR]) - 1))

        return DecisionPacket(
            session_id=self.session_id,
            chosen_actions=synthesized or proposals[:1],
            residual_objections=challenges,
            reopen_conditions=["Reopen if critical safety objection raised."],
            round_count=round_count,
            consensus_score=consensus_score,
        )

def _default_responder(archetype: Archetype,
                       history: list[Move],
                       topic: str) -> tuple[str, str]:
    """
    Default responder used in tests — returns deterministic scripted moves.
    Production replaces this with LLM calls.
    """
    script: dict[Archetype, list[tuple[str, str]]] = {
        Archetype.FRAMER:     [("propose",    f"Frame: {topic}")],
        Archetype.EXPLORER:   [("evidence",   "Evidence: supporting data")],
        Archetype.CHALLENGER: [("challenge",  "Challenge: risk concern"),
                               ("concede",    "Conceded after evidence")],
        Archetype.INTEGRATOR: [("reframe",    "Reframe: synthesizing"),
                               ("synthesize", f"Decision: proceed with {topic}")],
    }
    moves_by_arch = sum(1 for m in history if m.archetype == archetype)
    choices = script.get(archetype, [("propose", "default proposal")])
    act, content = choices[min(moves_by_arch, len(choices) - 1)]
    return act, content


# ---------------------------------------------------------------------------
# task_3219: consequential-prompt gate + Decision Packet from a live DCI flow
# ---------------------------------------------------------------------------
import re as _re

DEFAULT_CONSEQUENTIAL_PATTERNS = (
    r"\b(delete|remove|wipe|erase|format|destroy|drop|truncate|purge)\b",
    r"\b(rm\s+-rf|mkfs|dd\s+if=|git\s+push|force[- ]push|reset\s+--hard)\b",
    r"\b(deploy|publish|release|install|uninstall|upgrade|reboot|shutdown|"
    r"bootc\s+switch|bootc\s+upgrade|daemon-reload|systemctl\s+(stop|disable|mask))\b",
    r"\b(production|prod|credentials?|secrets?|passwords?|api[- ]keys?|"
    r"firewall|kernel\s+args?|partition)\b",
)

def is_consequential(text: str, patterns=None) -> bool:
    """True when the prompt names a high-consequence operation."""
    if not text:
        return False
    for pat in (patterns or DEFAULT_CONSEQUENTIAL_PATTERNS):
        try:
            if _re.search(pat, text, _re.IGNORECASE):
                return True
        except _re.error:
            continue
    return False

def packet_from_flow(result: dict, session_id: str | None = None) -> DecisionPacket:
    """Map a run_dci_flow() result onto the structured DecisionPacket."""
    result = result or {}
    decision = result.get("decision") or {}
    dissents = result.get("dissents") or []
    chosen = [str(decision["content"])] if decision.get("content") else []
    objections = [str(d.get("content") or "")[:500] for d in dissents]
    n = int(result.get("rounds_used") or 0)
    if decision and not dissents and result.get("converged"):
        score = 1.0
    elif decision:
        score = 0.5 if dissents else 0.75
    else:
        score = 0.0
    return DecisionPacket(
        session_id=session_id or str(uuid.uuid4()),
        chosen_actions=chosen,
        residual_objections=objections,
        reopen_conditions=["Reopen if critical safety objection raised."]
        + (["Reopen: deliberation did not converge."] if not result.get("converged") else []),
        round_count=n,
        consensus_score=score,
    )

# ---------------------------------------------------------------------------
# task_329: Bounded Reflection Loop Convergence
# ---------------------------------------------------------------------------
import difflib
import re

@dataclass
class DeliberationConfig:
    """Configuration for bounded deliberation/reflection convergence."""
    max_iterations: int = 3
    min_iterations: int = 1
    convergence_threshold: float = 0.05
    timeout_seconds: float = 30.0

    def to_dict(self) -> dict[str, Any]:
        return {
            "max_iterations":        self.max_iterations,
            "min_iterations":        self.min_iterations,
            "convergence_threshold": self.convergence_threshold,
            "timeout_seconds":       self.timeout_seconds,
        }

@dataclass
class DeliberationTurn:
    """One critique-revision cycle."""
    turn_index: int
    critique: str
    draft: str
    semantic_delta: float
    timestamp: float = field(default_factory=time.monotonic)
    tokens_used: int = 0        # what the critique-revision round cost, when the caller knows
    duration_ms: float = 0.0

    def to_dict(self) -> dict[str, Any]:
        return {
            "turn_index":     self.turn_index,
            "critique":       self.critique,
            "draft":          self.draft,
            "semantic_delta": self.semantic_delta,
            "tokens_used":    self.tokens_used,
            "duration_ms":    self.duration_ms,
        }

@dataclass
class DeliberationState:
    """Accumulated state across bounded deliberation iterations."""
    initial_prompt: str
    current_draft: str
    turns: list[DeliberationTurn] = field(default_factory=list)
    is_converged: bool = False
    exit_reason: str = ""
    final_output: str = ""

    def to_dict(self) -> dict[str, Any]:
        return {
            "initial_prompt":   self.initial_prompt,
            "current_draft":    self.current_draft,
            "total_iterations": len(self.turns),
            "is_converged":     self.is_converged,
            "exit_reason":      self.exit_reason,
            "final_output":     self.final_output,
            "turns":            [t.to_dict() for t in self.turns],
        }

class SemanticDeltaCalculator:
    """Calculates semantic distance between successive drafts (0.0=identical, 1.0=disjoint)."""

    _TOKEN_RE = re.compile(r"\w+", re.UNICODE)

    def calculate_delta(self, text_a: str, text_b: str) -> float:
        """Distance over WORDS, not characters.

        A character diff is not a semantic measure: two drafts sharing no word
        at all still score ~0.77 similar on letter overlap alone, which both
        understates real rewrites and makes the convergence threshold mean
        different things at different draft lengths. Comparing token sequences
        keeps ordering sensitivity (still difflib) while giving disjoint drafts
        the 1.0 they deserve -- and it is cheaper on long drafts, because the
        sequences are words rather than characters.
        """
        if text_a == text_b:
            return 0.0
        tokens_a = self._TOKEN_RE.findall(text_a.lower())
        tokens_b = self._TOKEN_RE.findall(text_b.lower())
        if not tokens_a and not tokens_b:
            # Whitespace/punctuation-only drafts that differ only in layout.
            return 0.0 if text_a.strip() == text_b.strip() else 1.0
        similarity = difflib.SequenceMatcher(None, tokens_a, tokens_b).ratio()
        return max(0.0, min(1.0, 1.0 - similarity))

def calculate_semantic_delta(text_a: str, text_b: str) -> float:
    return SemanticDeltaCalculator().calculate_delta(text_a, text_b)

class BoundedDeliberationEngine:
    """Manages reflection loop convergence based on diminishing returns and max iteration limits."""

    def __init__(self,
                 config: DeliberationConfig | None = None,
                 calculator: SemanticDeltaCalculator | None = None) -> None:
        self.config = config or DeliberationConfig()
        self.calculator = calculator or SemanticDeltaCalculator()

    def step(self, state: DeliberationState, critique: str, revision: str) -> bool:
        critique_upper = critique.upper()
        approved = ("APPROVED" in critique_upper
                    or "NO FURTHER CHANGES" in critique_upper)

        delta = self.calculator.calculate_delta(state.current_draft, revision)
        turn = DeliberationTurn(
            turn_index=len(state.turns) + 1,
            critique=critique,
            draft=revision,
            semantic_delta=delta,
            timestamp=time.monotonic()
        )
        state.turns.append(turn)
        state.current_draft = revision
        state.final_output = revision

        # Both voluntary exits are floored by min_iterations: neither an
        # approving critique nor a near-identical first revision is evidence
        # that the loop has converged, so a caller can demand a second opinion
        # before the engine may stop. The max_iterations ceiling below is
        # deliberately not floored -- the ceiling always wins.
        floor_met = len(state.turns) >= self.config.min_iterations

        if approved and floor_met:
            state.is_converged = True
            state.exit_reason = "converged_critique_passed"
            return True

        if delta < self.config.convergence_threshold and floor_met:
            state.is_converged = True
            state.exit_reason = "converged_diminishing_returns"
            return True

        if len(state.turns) >= self.config.max_iterations:
            state.is_converged = True
            state.exit_reason = "max_iterations"
            return True

        return False

# Backwards compatibility / alias
DeliberationEngine = BoundedDeliberationEngine

def run_bounded_deliberation(
    initial_prompt: str,
    initial_draft: str,
    critique_fn: Any,
    revision_fn: Any,
    max_iterations: int = 3,
    convergence_threshold: float = 0.05
) -> DeliberationState:
    config = DeliberationConfig(max_iterations=max_iterations, convergence_threshold=convergence_threshold)
    engine = BoundedDeliberationEngine(config=config)
    state = DeliberationState(initial_prompt=initial_prompt, current_draft=initial_draft, final_output=initial_draft)

    for i in range(max_iterations):
        critique = critique_fn(initial_prompt, state.current_draft)
        revision = revision_fn(initial_prompt, state.current_draft, critique)
        if engine.step(state, critique, revision):
            break

    return state


# ---------------------------------------------------------------------------
# task_156: MAO-02 Model-Gated Deliberation & Persisted Decision Packet
# ---------------------------------------------------------------------------
import datetime as _dt
import hashlib as _hashlib
import math as _math
import os as _os
import tempfile as _tempfile
import tomllib as _tomllib
from pathlib import Path as _Path

DECISION_PACKET_SCHEMA_VERSION = "mios.mao02.decision_packet.v1"

_PACKET_ID_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$")
_SHA256_HEX_RE = re.compile(r"^[0-9a-f]{64}$")
_FORBIDDEN_CLOUD_ENDPOINT_SUBSTRINGS = (
    "api.openai.com",
    "api.anthropic.com",
    "generativelanguage.googleapis.com",
    "googleapis.com",
)

# OpenAI-format strict JSON Schema for persisted MAO-02 Decision Packets.
DECISION_PACKET_SCHEMA: dict[str, Any] = {
    "type": "object",
    "additionalProperties": False,
    "required": [
        "schema_version",
        "packet_id",
        "session_id",
        "topic",
        "gate_decision",
        "quorum",
        "chosen_actions",
        "rationale",
        "residual_objections",
        "reopen_conditions",
        "round_count",
        "consensus_score",
        "provenance",
        "integrity_sha256",
    ],
    "properties": {
        "schema_version": {
            "type": "string",
            "enum": [DECISION_PACKET_SCHEMA_VERSION],
        },
        "packet_id": {"type": "string", "minLength": 1},
        "session_id": {"type": "string", "minLength": 1},
        "topic": {"type": "string", "minLength": 1},
        "gate_decision": {
            "type": "object",
            "additionalProperties": False,
            "required": [
                "gated",
                "gate_model",
                "trigger_score",
                "threshold",
                "reason",
            ],
            "properties": {
                "gated": {"type": "boolean"},
                "gate_model": {"type": "string", "minLength": 1},
                "trigger_score": {"type": "number", "minimum": 0.0, "maximum": 1.0},
                "threshold": {"type": "number", "minimum": 0.0, "maximum": 1.0},
                "reason": {"type": "string", "minLength": 1},
            },
        },
        "quorum": {
            "type": "object",
            "additionalProperties": False,
            "required": [
                "required",
                "participating",
                "participants",
                "concessions",
            ],
            "properties": {
                "required": {"type": "integer", "minimum": 2},
                "participating": {"type": "integer", "minimum": 2},
                "participants": {
                    "type": "array",
                    "minItems": 2,
                    "items": {"type": "string", "minLength": 1},
                },
                "concessions": {"type": "integer", "minimum": 0},
            },
        },
        "chosen_actions": {
            "type": "array",
            "minItems": 1,
            "items": {"type": "string", "minLength": 1},
        },
        "rationale": {"type": "string", "minLength": 1},
        "residual_objections": {
            "type": "array",
            "items": {"type": "string"},
        },
        "reopen_conditions": {
            "type": "array",
            "minItems": 1,
            "items": {"type": "string", "minLength": 1},
        },
        "round_count": {"type": "integer", "minimum": 1},
        "consensus_score": {"type": "number", "minimum": 0.0, "maximum": 1.0},
        "provenance": {
            "type": "object",
            "additionalProperties": False,
            "required": [
                "task_id",
                "deliberation_models",
                "endpoint_ref",
                "created_at",
                "config_source",
            ],
            "properties": {
                "task_id": {"type": "string", "minLength": 1},
                "deliberation_models": {
                    "type": "array",
                    "minItems": 1,
                    "items": {"type": "string", "minLength": 1},
                },
                "endpoint_ref": {"type": "string", "minLength": 1},
                "created_at": {"type": "string", "minLength": 1},
                "config_source": {"type": "string", "minLength": 1},
            },
        },
        "integrity_sha256": {"type": "string", "minLength": 64, "maxLength": 64},
    },
}


class DecisionPacketValidationError(ValueError):
    """Fail-closed validation error for MAO-02 Decision Packets and model gates."""

    def __init__(self, code: str, detail: str) -> None:
        self.code = code
        self.detail = detail
        super().__init__(f"{code}: {detail}")


@dataclass(frozen=True)
class ModelGatePolicy:
    """Policy governing model-gated structured deliberation thresholds and quorum."""
    enabled: bool = True
    trigger_threshold: float = 0.7
    min_quorum: int = 2
    min_consensus_score: float = 0.5
    allowed_gate_models: tuple[str, ...] = ()

    def __post_init__(self) -> None:
        if not isinstance(self.enabled, bool):
            raise DecisionPacketValidationError("invalid_policy", "enabled must be a bool")
        if _is_bad_unit_float(self.trigger_threshold):
            raise DecisionPacketValidationError(
                "invalid_policy", "trigger_threshold must be a finite float in [0.0, 1.0]"
            )
        if not isinstance(self.min_quorum, int) or isinstance(self.min_quorum, bool) or self.min_quorum < 2:
            raise DecisionPacketValidationError(
                "invalid_policy", "min_quorum must be an integer >= 2"
            )
        if _is_bad_unit_float(self.min_consensus_score):
            raise DecisionPacketValidationError(
                "invalid_policy", "min_consensus_score must be a finite float in [0.0, 1.0]"
            )


@dataclass(frozen=True)
class ModelGateResult:
    """Outcome of evaluating whether a task crosses the model-gated deliberation threshold."""
    should_deliberate: bool
    gate_model: str
    trigger_score: float
    threshold: float
    reason: str

    def to_gate_decision(self) -> dict[str, Any]:
        return {
            "gated": self.should_deliberate,
            "gate_model": self.gate_model,
            "trigger_score": self.trigger_score,
            "threshold": self.threshold,
            "reason": self.reason,
        }


def _is_bad_unit_float(value: Any) -> bool:
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        return True
    fval = float(value)
    return _math.isnan(fval) or _math.isinf(fval) or fval < 0.0 or fval > 1.0


def _is_nonempty_str(value: Any) -> bool:
    return isinstance(value, str) and bool(value.strip())


def _is_int(value: Any) -> bool:
    return isinstance(value, int) and not isinstance(value, bool)


def load_deliberation_policy_from_toml(
    toml_path: str | _Path,
    *,
    trigger_threshold: float = 0.7,
    allowed_gate_models: tuple[str, ...] = (),
) -> ModelGatePolicy:
    """Load MAO-02 deliberation thresholds from usr/share/mios/mios.toml ([dci] + [consensus])."""
    path = _Path(toml_path)
    with path.open("rb") as fh:
        data = _tomllib.load(fh)
    dci_sec = data.get("dci") or {}
    consensus_sec = data.get("consensus") or {}
    enabled = bool(dci_sec.get("flow_enabled", False))
    min_quorum = int(consensus_sec.get("min_lanes", 2))
    min_consensus = float(consensus_sec.get("threshold", 0.5))
    return ModelGatePolicy(
        enabled=enabled,
        trigger_threshold=trigger_threshold,
        min_quorum=max(2, min_quorum),
        min_consensus_score=min_consensus,
        allowed_gate_models=allowed_gate_models,
    )


def evaluate_deliberation_gate(
    policy: ModelGatePolicy,
    *,
    gate_model: str,
    trigger_score: float,
    reason: str,
    bypass_requested: bool = False,
) -> ModelGateResult:
    """Evaluate model-gated deliberation thresholds fail-closed.

    Rejects ungated bypass attempts, missing/disallowed gate models, out-of-range
    trigger scores, and empty gate rationales.
    """
    if bypass_requested:
        raise DecisionPacketValidationError(
            "ungated_model_bypass",
            "Deliberation cannot bypass the model gate; bypass_requested=True is forbidden.",
        )
    if not _is_nonempty_str(gate_model):
        raise DecisionPacketValidationError(
            "ungated_model_bypass",
            "gate_model must be a non-empty model identifier.",
        )
    if policy.allowed_gate_models and gate_model not in policy.allowed_gate_models:
        raise DecisionPacketValidationError(
            "ungated_model_bypass",
            f"gate_model '{gate_model}' is not in policy.allowed_gate_models.",
        )
    if _is_bad_unit_float(trigger_score):
        raise DecisionPacketValidationError(
            "invalid_gate_score",
            "trigger_score must be a finite number in [0.0, 1.0].",
        )
    if not _is_nonempty_str(reason):
        raise DecisionPacketValidationError(
            "missing_rationale",
            "Model gate evaluation requires a non-empty reason.",
        )
    score = float(trigger_score)
    should_run = bool(policy.enabled and score >= policy.trigger_threshold)
    return ModelGateResult(
        should_deliberate=should_run,
        gate_model=gate_model.strip(),
        trigger_score=score,
        threshold=float(policy.trigger_threshold),
        reason=reason.strip(),
    )


def compute_packet_digest(payload: dict[str, Any]) -> str:
    """Compute canonical SHA-256 hex digest over a Decision Packet excluding integrity_sha256."""
    body = {k: v for k, v in payload.items() if k != "integrity_sha256"}
    canonical = json.dumps(body, sort_keys=True, separators=(",", ":"), ensure_ascii=True)
    return _hashlib.sha256(canonical.encode("utf-8")).hexdigest()


def validate_decision_packet(
    payload: Any,
    *,
    policy: ModelGatePolicy | None = None,
    verify_integrity: bool = True,
) -> dict[str, Any]:
    """Deterministically validate a persisted MAO-02 Decision Packet fail-closed."""
    if not isinstance(payload, dict):
        raise DecisionPacketValidationError("corrupt_packet", "Decision Packet must be a JSON object.")

    required_top = set(DECISION_PACKET_SCHEMA["required"])
    actual_top = set(payload.keys())
    missing_top = sorted(required_top - actual_top)
    if missing_top:
        if "rationale" in missing_top:
            raise DecisionPacketValidationError("missing_rationale", "Required field 'rationale' is missing.")
        if "quorum" in missing_top:
            raise DecisionPacketValidationError("quorum_unmet", "Required field 'quorum' is missing.")
        if "gate_decision" in missing_top:
            raise DecisionPacketValidationError("ungated_model_bypass", "Required field 'gate_decision' is missing.")
        if "provenance" in missing_top:
            raise DecisionPacketValidationError("provenance_incomplete", "Required field 'provenance' is missing.")
        if "integrity_sha256" in missing_top:
            raise DecisionPacketValidationError("corrupt_packet", "Required field 'integrity_sha256' is missing.")
        raise DecisionPacketValidationError(
            "schema_violation", f"Missing required top-level fields: {', '.join(missing_top)}"
        )

    extra_top = sorted(actual_top - required_top)
    if extra_top:
        raise DecisionPacketValidationError(
            "schema_violation", f"Unexpected top-level fields: {', '.join(extra_top)}"
        )

    if payload["schema_version"] != DECISION_PACKET_SCHEMA_VERSION:
        raise DecisionPacketValidationError(
            "schema_violation",
            f"Unsupported schema_version: {payload['schema_version']!r}",
        )

    packet_id = payload["packet_id"]
    if not _is_nonempty_str(packet_id) or not _PACKET_ID_RE.match(packet_id):
        raise DecisionPacketValidationError(
            "schema_violation", "packet_id must match ^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$"
        )
    if not _is_nonempty_str(payload["session_id"]):
        raise DecisionPacketValidationError("schema_violation", "session_id must be a non-empty string.")
    if not _is_nonempty_str(payload["topic"]):
        raise DecisionPacketValidationError("schema_violation", "topic must be a non-empty string.")

    # Validate rationale
    if not _is_nonempty_str(payload["rationale"]):
        raise DecisionPacketValidationError("missing_rationale", "rationale must be a non-empty string.")

    # Validate gate_decision (fail closed on ungated bypass)
    gate = payload["gate_decision"]
    if not isinstance(gate, dict):
        raise DecisionPacketValidationError("ungated_model_bypass", "gate_decision must be an object.")
    gate_req = set(DECISION_PACKET_SCHEMA["properties"]["gate_decision"]["required"])
    if set(gate.keys()) != gate_req:
        raise DecisionPacketValidationError(
            "ungated_model_bypass", "gate_decision fields do not match strict schema."
        )
    if gate["gated"] is not True:
        raise DecisionPacketValidationError(
            "ungated_model_bypass", "Persisted Decision Packet requires gate_decision.gated == True."
        )
    if not _is_nonempty_str(gate["gate_model"]):
        raise DecisionPacketValidationError(
            "ungated_model_bypass", "gate_decision.gate_model must be a non-empty string."
        )
    if not _is_nonempty_str(gate["reason"]):
        raise DecisionPacketValidationError(
            "missing_rationale", "gate_decision.reason must be a non-empty string."
        )
    if _is_bad_unit_float(gate["trigger_score"]) or _is_bad_unit_float(gate["threshold"]):
        raise DecisionPacketValidationError(
            "ungated_model_bypass", "gate_decision scores must be finite floats in [0.0, 1.0]."
        )
    if float(gate["trigger_score"]) < float(gate["threshold"]):
        raise DecisionPacketValidationError(
            "ungated_model_bypass",
            f"trigger_score ({gate['trigger_score']}) is below threshold ({gate['threshold']}).",
        )
    if policy is not None:
        if policy.allowed_gate_models and gate["gate_model"] not in policy.allowed_gate_models:
            raise DecisionPacketValidationError(
                "ungated_model_bypass",
                f"gate_model '{gate['gate_model']}' is not permitted by policy.",
            )
        if float(gate["trigger_score"]) < float(policy.trigger_threshold):
            raise DecisionPacketValidationError(
                "ungated_model_bypass",
                f"trigger_score ({gate['trigger_score']}) is below policy.trigger_threshold ({policy.trigger_threshold}).",
            )

    # Validate quorum
    quorum = payload["quorum"]
    if not isinstance(quorum, dict):
        raise DecisionPacketValidationError("quorum_unmet", "quorum must be an object.")
    quorum_req = set(DECISION_PACKET_SCHEMA["properties"]["quorum"]["required"])
    if set(quorum.keys()) != quorum_req:
        raise DecisionPacketValidationError("quorum_unmet", "quorum fields do not match strict schema.")
    min_q = policy.min_quorum if policy is not None else 2
    if not _is_int(quorum["required"]) or quorum["required"] < min_q:
        raise DecisionPacketValidationError(
            "quorum_unmet", f"quorum.required must be an integer >= {min_q}."
        )
    if not _is_int(quorum["participating"]) or quorum["participating"] < quorum["required"]:
        raise DecisionPacketValidationError(
            "quorum_unmet",
            f"quorum.participating ({quorum['participating']}) is below quorum.required ({quorum['required']}).",
        )
    participants = quorum["participants"]
    if (
        not isinstance(participants, list)
        or len(participants) != quorum["participating"]
        or not all(_is_nonempty_str(p) for p in participants)
        or len(set(participants)) != len(participants)
    ):
        raise DecisionPacketValidationError(
            "quorum_unmet",
            "quorum.participants must be a list of unique non-empty strings matching participating count.",
        )
    if not _is_int(quorum["concessions"]) or quorum["concessions"] < 0 or quorum["concessions"] > quorum["participating"]:
        raise DecisionPacketValidationError(
            "quorum_unmet", "quorum.concessions must be an integer in [0, participating]."
        )

    # Validate actions, objections, reopen conditions, rounds, consensus
    chosen_actions = payload["chosen_actions"]
    if not isinstance(chosen_actions, list) or not chosen_actions or not all(_is_nonempty_str(a) for a in chosen_actions):
        raise DecisionPacketValidationError("schema_violation", "chosen_actions must be a non-empty list of non-empty strings.")
    residual_objections = payload["residual_objections"]
    if not isinstance(residual_objections, list) or not all(isinstance(o, str) for o in residual_objections):
        raise DecisionPacketValidationError("schema_violation", "residual_objections must be a list of strings.")
    reopen_conditions = payload["reopen_conditions"]
    if not isinstance(reopen_conditions, list) or not reopen_conditions or not all(_is_nonempty_str(c) for c in reopen_conditions):
        raise DecisionPacketValidationError("schema_violation", "reopen_conditions must be a non-empty list of non-empty strings.")
    if not _is_int(payload["round_count"]) or payload["round_count"] < 1:
        raise DecisionPacketValidationError("schema_violation", "round_count must be an integer >= 1.")
    if _is_bad_unit_float(payload["consensus_score"]):
        raise DecisionPacketValidationError("schema_violation", "consensus_score must be a finite float in [0.0, 1.0].")
    if policy is not None and float(payload["consensus_score"]) < float(policy.min_consensus_score):
        raise DecisionPacketValidationError(
            "quorum_unmet",
            f"consensus_score ({payload['consensus_score']}) is below policy.min_consensus_score ({policy.min_consensus_score}).",
        )

    # Validate provenance (including Law 5 endpoint contract)
    prov = payload["provenance"]
    if not isinstance(prov, dict):
        raise DecisionPacketValidationError("provenance_incomplete", "provenance must be an object.")
    prov_req = set(DECISION_PACKET_SCHEMA["properties"]["provenance"]["required"])
    if set(prov.keys()) != prov_req:
        raise DecisionPacketValidationError(
            "provenance_incomplete", "provenance fields do not match strict schema."
        )
    if not _is_nonempty_str(prov["task_id"]):
        raise DecisionPacketValidationError("provenance_incomplete", "provenance.task_id is required.")
    d_models = prov["deliberation_models"]
    if not isinstance(d_models, list) or not d_models or not all(_is_nonempty_str(m) for m in d_models):
        raise DecisionPacketValidationError(
            "provenance_incomplete", "provenance.deliberation_models must be a non-empty list of model names."
        )
    endpoint_ref = prov["endpoint_ref"]
    if not _is_nonempty_str(endpoint_ref):
        raise DecisionPacketValidationError("provenance_incomplete", "provenance.endpoint_ref is required.")
    ep_lower = endpoint_ref.lower()
    if any(bad in ep_lower for bad in _FORBIDDEN_CLOUD_ENDPOINT_SUBSTRINGS):
        raise DecisionPacketValidationError(
            "provenance_incomplete",
            f"provenance.endpoint_ref violates Law 5 (forbidden vendor-cloud URL): {endpoint_ref}",
        )
    if not _is_nonempty_str(prov["created_at"]):
        raise DecisionPacketValidationError("provenance_incomplete", "provenance.created_at is required.")
    if not _is_nonempty_str(prov["config_source"]):
        raise DecisionPacketValidationError("provenance_incomplete", "provenance.config_source is required.")

    # Validate cryptographic integrity digest
    digest = payload["integrity_sha256"]
    if not isinstance(digest, str) or not _SHA256_HEX_RE.match(digest):
        raise DecisionPacketValidationError(
            "corrupt_packet", "integrity_sha256 must be a 64-character lowercase hex SHA-256 digest."
        )
    if verify_integrity:
        expected = compute_packet_digest(payload)
        if digest != expected:
            raise DecisionPacketValidationError(
                "corrupt_packet",
                f"integrity_sha256 mismatch: expected {expected}, got {digest}",
            )

    return payload


def build_persisted_decision_packet(
    packet: DecisionPacket,
    *,
    topic: str,
    gate_result: ModelGateResult,
    rationale: str,
    participants: list[str],
    concessions: int,
    required_quorum: int = 2,
    task_id: str = "task_156",
    deliberation_models: list[str] | None = None,
    endpoint_ref: str = "MIOS_AI_ENDPOINT",
    config_source: str = "usr/share/mios/mios.toml",
    packet_id: str | None = None,
    created_at: str | None = None,
    policy: ModelGatePolicy | None = None,
) -> dict[str, Any]:
    """Construct, digest-seal, and validate a persisted MAO-02 Decision Packet."""
    if not gate_result.should_deliberate:
        raise DecisionPacketValidationError(
            "ungated_model_bypass",
            "Cannot build a persisted Decision Packet when ModelGateResult.should_deliberate is False.",
        )
    pid = packet_id or f"dp-{packet.session_id}"
    ts = created_at or _dt.datetime.now(_dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    models = list(deliberation_models) if deliberation_models is not None else [gate_result.gate_model]
    payload: dict[str, Any] = {
        "schema_version": DECISION_PACKET_SCHEMA_VERSION,
        "packet_id": pid,
        "session_id": packet.session_id,
        "topic": topic,
        "gate_decision": gate_result.to_gate_decision(),
        "quorum": {
            "required": required_quorum,
            "participating": len(participants),
            "participants": list(participants),
            "concessions": concessions,
        },
        "chosen_actions": list(packet.chosen_actions),
        "rationale": rationale,
        "residual_objections": list(packet.residual_objections),
        "reopen_conditions": list(packet.reopen_conditions),
        "round_count": packet.round_count,
        "consensus_score": round(float(packet.consensus_score), 6),
        "provenance": {
            "task_id": task_id,
            "deliberation_models": models,
            "endpoint_ref": endpoint_ref,
            "created_at": ts,
            "config_source": config_source,
        },
        "integrity_sha256": "",
    }
    payload["integrity_sha256"] = compute_packet_digest(payload)
    return validate_decision_packet(payload, policy=policy, verify_integrity=True)


class DecisionPacketStore:
    """Atomic, fail-closed persistence store for MAO-02 Decision Packets."""

    def __init__(
        self,
        root_dir: str | _Path,
        policy: ModelGatePolicy | None = None,
    ) -> None:
        self.root_dir = _Path(root_dir)
        self.policy = policy

    def _packet_path(self, packet_id: str) -> _Path:
        if not _is_nonempty_str(packet_id) or not _PACKET_ID_RE.match(packet_id):
            raise DecisionPacketValidationError(
                "schema_violation", f"Invalid packet_id for storage path: {packet_id!r}"
            )
        return self.root_dir / f"{packet_id}.json"

    def persist(self, packet: dict[str, Any]) -> _Path:
        """Validate fail-closed and atomically write the Decision Packet to disk."""
        validated = validate_decision_packet(packet, policy=self.policy, verify_integrity=True)
        dest = self._packet_path(validated["packet_id"])
        self.root_dir.mkdir(parents=True, exist_ok=True)
        encoded = json.dumps(validated, sort_keys=True, indent=2, ensure_ascii=True) + "\n"
        fd, tmp_name = _tempfile.mkstemp(prefix=".dp-", suffix=".tmp", dir=str(self.root_dir))
        try:
            with _os.fdopen(fd, "w", encoding="utf-8") as fh:
                fh.write(encoded)
                fh.flush()
                _os.fsync(fh.fileno())
            _os.replace(tmp_name, dest)
        except Exception:
            try:
                _os.unlink(tmp_name)
            except OSError:
                pass
            raise
        return dest

    def load(self, packet_id: str) -> dict[str, Any]:
        """Read and fail-closed re-verify a persisted Decision Packet from disk."""
        path = self._packet_path(packet_id)
        try:
            raw = path.read_text(encoding="utf-8")
        except OSError as exc:
            raise DecisionPacketValidationError(
                "corrupt_packet", f"Unable to read packet '{packet_id}': {exc}"
            ) from exc
        try:
            parsed = json.loads(raw)
        except json.JSONDecodeError as exc:
            raise DecisionPacketValidationError(
                "corrupt_packet", f"Malformed JSON in packet '{packet_id}': {exc}"
            ) from exc
        return validate_decision_packet(parsed, policy=self.policy, verify_integrity=True)

    def list_packets(self) -> list[str]:
        """List persisted packet IDs in deterministic sorted order."""
        if not self.root_dir.exists():
            return []
        return sorted(p.stem for p in self.root_dir.glob("*.json") if p.is_file())

