# AI-hint: MAO-08 SSOT fan-out topology and debate protocol selector (task_162); resolves star/ring/mesh/tree topology and debate/critique rounds strictly from layered MiOS SSOT with fail-closed validation and zero hardcoded fallbacks.
# AI-doc: usr/share/doc/mios/manual/routing.md
# AI-related: usr/share/mios/mios.toml, usr/lib/mios/agent-pipe/mios_pipe/kernel/config.py, usr/lib/mios/agent-pipe/mios_pipe/routing/fanout.py, usr/lib/mios/agent-pipe/mios_deliberate.py, tests/test-task-162-mao08-topology-ssot.py
"""MAO-08: SSOT-driven fan-out topology and debate protocol selector.

Resolves council/swarm fan-out topology (star, ring, mesh, tree), debate
protocol (single_pass, critique, debate, deliberative), and bounded critique
round counts strictly from the layered MiOS SSOT (vendor < host < user).

Invariants enforced (fail-closed):
- No hardcoded fallback topology, debate protocol, or round count is ever
  substituted when SSOT configuration is absent or incomplete.
- Unknown topologies, unknown debate protocols, out-of-bounds round counts,
  and protocol/round contradictions raise typed ``TopologySSOTError`` errors.
- Layered resolution follows the MiOS profile contract: higher layers win,
  while empty strings or ``None`` never clobber non-empty values below them.
"""

from __future__ import annotations

import tomllib
from dataclasses import dataclass, field
from enum import Enum
from pathlib import Path
from typing import Any, Mapping, Sequence

__all__ = [
    "MAX_ALLOWED_ROUNDS",
    "FanoutTopology",
    "DebateProtocol",
    "TopologySSOTError",
    "HardcodedFallbackError",
    "MissingTopologyConfigError",
    "UnknownTopologyError",
    "UnknownDebateProtocolError",
    "InvalidRoundBoundsError",
    "TopologySelection",
    "ExecutionEdge",
    "TopologyRoundPlan",
    "TopologyPlan",
    "extract_council_section",
    "merge_ssot_layers",
    "select_from_ssot_dict",
    "select_from_toml_files",
    "build_execution_plan",
    "audit_ssot_source",
]

# Hard upper safety bound on critique/debate rounds to prevent runaway loops.
MAX_ALLOWED_ROUNDS = 16

_TOPOLOGY_KEYS = ("fanout_topology", "topology")
_PROTOCOL_KEY = "debate_protocol"
_ROUNDS_KEY = "critique_rounds"
_MAX_ROUNDS_KEY = "max_critique_rounds"


class FanoutTopology(str, Enum):
    """Supported council/swarm fan-out communication topologies."""

    STAR = "star"
    RING = "ring"
    MESH = "mesh"
    TREE = "tree"


class DebateProtocol(str, Enum):
    """Supported multi-agent debate and critique protocols."""

    SINGLE_PASS = "single_pass"
    CRITIQUE = "critique"
    DEBATE = "debate"
    DELIBERATIVE = "deliberative"


_MULTI_ROUND_PROTOCOLS = frozenset(
    {
        DebateProtocol.CRITIQUE,
        DebateProtocol.DEBATE,
        DebateProtocol.DELIBERATIVE,
    }
)


class TopologySSOTError(ValueError):
    """Base fail-closed error for MAO-08 SSOT topology/protocol resolution."""


class HardcodedFallbackError(TopologySSOTError):
    """Raised when a caller attempts to bypass SSOT via a hardcoded fallback."""


class MissingTopologyConfigError(TopologySSOTError):
    """Raised when required MAO-08 SSOT topology or debate keys are missing."""


class UnknownTopologyError(TopologySSOTError):
    """Raised when an unsupported fan-out topology is configured in SSOT."""


class UnknownDebateProtocolError(TopologySSOTError):
    """Raised when an unsupported debate protocol is configured in SSOT."""


class InvalidRoundBoundsError(TopologySSOTError):
    """Raised when critique/debate round counts violate bounds or protocol rules."""


@dataclass(frozen=True)
class TopologySelection:
    """Verified, immutable MAO-08 topology and debate protocol selection."""

    topology: FanoutTopology
    debate_protocol: DebateProtocol
    critique_rounds: int
    max_critique_rounds: int
    source_section: str
    source_layer: str
    key_provenance: Mapping[str, str] = field(default_factory=dict)

    @property
    def total_rounds(self) -> int:
        """Initial proposal round plus configured critique/debate rounds."""
        return 1 + self.critique_rounds

    def to_dict(self) -> dict[str, Any]:
        return {
            "topology": self.topology.value,
            "debate_protocol": self.debate_protocol.value,
            "critique_rounds": self.critique_rounds,
            "max_critique_rounds": self.max_critique_rounds,
            "total_rounds": self.total_rounds,
            "source_section": self.source_section,
            "source_layer": self.source_layer,
            "key_provenance": dict(self.key_provenance),
        }


@dataclass(frozen=True)
class ExecutionEdge:
    """Single directed message hop between two participants in a round."""

    sender: str
    receiver: str
    phase: str


@dataclass(frozen=True)
class TopologyRoundPlan:
    """Ordered communication hops for a single execution round."""

    round_index: int
    phase: str
    edges: tuple[ExecutionEdge, ...]


@dataclass(frozen=True)
class TopologyPlan:
    """Complete round-by-round execution plan derived from a TopologySelection."""

    selection: TopologySelection
    coordinator: str
    participants: tuple[str, ...]
    rounds: tuple[TopologyRoundPlan, ...]

    @property
    def total_edges(self) -> int:
        return sum(len(r.edges) for r in self.rounds)


def _is_empty_value(val: Any) -> bool:
    if val is None:
        return True
    if isinstance(val, str) and not val.strip():
        return True
    return False


def _strict_int(value: Any, field_name: str) -> int:
    """Parse an integer strictly (rejecting bools, floats, and strings)."""
    if isinstance(value, bool) or not isinstance(value, int):
        raise InvalidRoundBoundsError(
            f"SSOT key '{field_name}' must be an integer, got {type(value).__name__}: {value!r}"
        )
    return value


def extract_council_section(toml_data: Mapping[str, Any]) -> tuple[str, dict[str, Any]]:
    """Locate the council table matching mios_pipe/kernel/config.py precedence.

    Checks ``[agent_pipe.council]`` first, then ``[council]``.
    Raises ``MissingTopologyConfigError`` if neither table exists or is non-empty.
    """
    if not isinstance(toml_data, Mapping):
        raise MissingTopologyConfigError("SSOT payload must be a mapping")

    agent_pipe = toml_data.get("agent_pipe")
    if isinstance(agent_pipe, Mapping):
        ap_council = agent_pipe.get("council")
        if isinstance(ap_council, Mapping) and ap_council:
            return ("agent_pipe.council", dict(ap_council))

    council = toml_data.get("council")
    if isinstance(council, Mapping) and council:
        return ("council", dict(council))

    raise MissingTopologyConfigError(
        "SSOT missing required [agent_pipe.council] or [council] section"
    )


def merge_ssot_layers(
    layers: Sequence[tuple[str, Mapping[str, Any]]],
) -> tuple[dict[str, Any], dict[str, str], str]:
    """Merge layered SSOT council tables in lowest-to-highest precedence order.

    Follows the MiOS 3-layer profile contract (vendor < host < user):
    - Higher layers override lower layers.
    - Empty strings or ``None`` do NOT override non-empty values below them.
    - Layers without a council section are skipped unless all layers lack one.

    Returns ``(merged_table, key_provenance, winning_section_name)``.
    """
    merged: dict[str, Any] = {}
    provenance: dict[str, str] = {}
    winning_section = ""

    for layer_name, toml_data in layers:
        try:
            section_name, table = extract_council_section(toml_data)
        except MissingTopologyConfigError:
            continue
        winning_section = section_name
        for key, val in table.items():
            if _is_empty_value(val):
                continue
            merged[key] = val
            provenance[key] = layer_name

    if not merged:
        raise MissingTopologyConfigError(
            "No layered SSOT source provided a [agent_pipe.council] or [council] section"
        )
    return (merged, provenance, winning_section)


def _resolve_topology_value(
    table: Mapping[str, Any], provenance: Mapping[str, str]
) -> tuple[FanoutTopology, str]:
    raw = None
    matched_key = ""
    for key in _TOPOLOGY_KEYS:
        if key in table and not _is_empty_value(table[key]):
            raw = table[key]
            matched_key = key
            break

    if raw is None:
        raise MissingTopologyConfigError(
            f"SSOT missing required topology key (expected one of {_TOPOLOGY_KEYS})"
        )
    if not isinstance(raw, str):
        raise UnknownTopologyError(
            f"SSOT topology '{matched_key}' must be a string, got {type(raw).__name__}"
        )

    normalized = raw.strip().lower()
    try:
        return (FanoutTopology(normalized), provenance.get(matched_key, "ssot"))
    except ValueError as exc:
        allowed = ", ".join(t.value for t in FanoutTopology)
        raise UnknownTopologyError(
            f"Unknown SSOT fan-out topology {raw!r}; allowed: {allowed}"
        ) from exc


def _resolve_protocol_value(
    table: Mapping[str, Any], provenance: Mapping[str, str]
) -> tuple[DebateProtocol, str]:
    if _PROTOCOL_KEY not in table or _is_empty_value(table[_PROTOCOL_KEY]):
        raise MissingTopologyConfigError(
            f"SSOT missing required debate protocol key '{_PROTOCOL_KEY}'"
        )
    raw = table[_PROTOCOL_KEY]
    if not isinstance(raw, str):
        raise UnknownDebateProtocolError(
            f"SSOT '{_PROTOCOL_KEY}' must be a string, got {type(raw).__name__}"
        )

    normalized = raw.strip().lower()
    try:
        return (DebateProtocol(normalized), provenance.get(_PROTOCOL_KEY, "ssot"))
    except ValueError as exc:
        allowed = ", ".join(p.value for p in DebateProtocol)
        raise UnknownDebateProtocolError(
            f"Unknown SSOT debate protocol {raw!r}; allowed: {allowed}"
        ) from exc


def _resolve_round_bounds(
    table: Mapping[str, Any], protocol: DebateProtocol
) -> tuple[int, int]:
    if _ROUNDS_KEY not in table or table[_ROUNDS_KEY] is None:
        raise MissingTopologyConfigError(
            f"SSOT missing required round count key '{_ROUNDS_KEY}'"
        )

    rounds = _strict_int(table[_ROUNDS_KEY], _ROUNDS_KEY)
    if rounds < 0:
        raise InvalidRoundBoundsError(
            f"SSOT '{_ROUNDS_KEY}' must be >= 0, got {rounds}"
        )
    if rounds > MAX_ALLOWED_ROUNDS:
        raise InvalidRoundBoundsError(
            f"SSOT '{_ROUNDS_KEY}' ({rounds}) exceeds hard safety ceiling ({MAX_ALLOWED_ROUNDS})"
        )

    if _MAX_ROUNDS_KEY in table and table[_MAX_ROUNDS_KEY] is not None:
        max_rounds = _strict_int(table[_MAX_ROUNDS_KEY], _MAX_ROUNDS_KEY)
        if max_rounds < 0:
            raise InvalidRoundBoundsError(
                f"SSOT '{_MAX_ROUNDS_KEY}' must be >= 0, got {max_rounds}"
            )
        if max_rounds > MAX_ALLOWED_ROUNDS:
            raise InvalidRoundBoundsError(
                f"SSOT '{_MAX_ROUNDS_KEY}' ({max_rounds}) exceeds hard safety ceiling ({MAX_ALLOWED_ROUNDS})"
            )
    else:
        max_rounds = MAX_ALLOWED_ROUNDS

    if rounds > max_rounds:
        raise InvalidRoundBoundsError(
            f"SSOT '{_ROUNDS_KEY}' ({rounds}) exceeds configured '{_MAX_ROUNDS_KEY}' ({max_rounds})"
        )

    if protocol is DebateProtocol.SINGLE_PASS and rounds != 0:
        raise InvalidRoundBoundsError(
            f"Protocol 'single_pass' requires critique_rounds == 0, got {rounds}"
        )
    if protocol in _MULTI_ROUND_PROTOCOLS and rounds < 1:
        raise InvalidRoundBoundsError(
            f"Protocol '{protocol.value}' requires critique_rounds >= 1, got {rounds}"
        )

    return (rounds, max_rounds)


def select_from_ssot_dict(
    ssot: Mapping[str, Any],
    *,
    source_layer: str = "ssot",
    allow_fallback: bool = False,
) -> TopologySelection:
    """Resolve and validate MAO-08 topology + debate config from a parsed SSOT dict.

    Fail-closed: raises ``HardcodedFallbackError`` if ``allow_fallback=True``.
    """
    if allow_fallback:
        raise HardcodedFallbackError(
            "MAO-08 forbids hardcoded topology/debate fallbacks; configure SSOT explicitly"
        )

    section_name, table = extract_council_section(ssot)
    provenance = {k: source_layer for k in table}
    return _build_selection(table, provenance, section_name, source_layer)


def _build_selection(
    table: Mapping[str, Any],
    provenance: Mapping[str, str],
    section_name: str,
    default_layer: str,
) -> TopologySelection:
    topology, topo_layer = _resolve_topology_value(table, provenance)
    protocol, _proto_layer = _resolve_protocol_value(table, provenance)
    rounds, max_rounds = _resolve_round_bounds(table, protocol)

    key_prov = {
        k: provenance.get(k, default_layer)
        for k in (*_TOPOLOGY_KEYS, _PROTOCOL_KEY, _ROUNDS_KEY, _MAX_ROUNDS_KEY)
        if k in table and not _is_empty_value(table[k])
    }
    return TopologySelection(
        topology=topology,
        debate_protocol=protocol,
        critique_rounds=rounds,
        max_critique_rounds=max_rounds,
        source_section=section_name,
        source_layer=topo_layer,
        key_provenance=key_prov,
    )


def select_from_toml_files(
    paths: Sequence[str | Path] | Sequence[tuple[str, str | Path]],
    *,
    allow_fallback: bool = False,
) -> TopologySelection:
    """Load and merge layered SSOT TOML files (lowest -> highest precedence).

    Accepts either plain file paths or ``(layer_name, path)`` pairs.
    Missing optional files in a multi-file stack are skipped; if no file exists
    or the merged result lacks required keys, raises ``MissingTopologyConfigError``.
    Malformed TOML raises ``TopologySSOTError``.
    """
    if allow_fallback:
        raise HardcodedFallbackError(
            "MAO-08 forbids hardcoded topology/debate fallbacks; configure SSOT explicitly"
        )

    if not paths:
        raise MissingTopologyConfigError("No SSOT TOML paths supplied")

    loaded_layers: list[tuple[str, dict[str, Any]]] = []
    for idx, entry in enumerate(paths):
        if isinstance(entry, tuple) and len(entry) == 2:
            layer_name, raw_path = entry
        else:
            layer_name = f"layer_{idx}"
            raw_path = entry
        p = Path(raw_path)
        if not p.is_file():
            continue
        try:
            with p.open("rb") as fh:
                parsed = tomllib.load(fh)
        except (OSError, tomllib.TOMLDecodeError) as exc:
            raise TopologySSOTError(f"Failed to parse SSOT TOML {p}: {exc}") from exc
        loaded_layers.append((str(layer_name), parsed))

    if not loaded_layers:
        raise MissingTopologyConfigError("None of the supplied SSOT TOML files exist")

    merged, provenance, section_name = merge_ssot_layers(loaded_layers)
    top_layer = loaded_layers[-1][0]
    return _build_selection(merged, provenance, section_name, top_layer)


def _round_edges(
    topology: FanoutTopology,
    coordinator: str,
    participants: tuple[str, ...],
    phase: str,
) -> tuple[ExecutionEdge, ...]:
    edges: list[ExecutionEdge] = []
    n = len(participants)
    if topology is FanoutTopology.STAR:
        for p in participants:
            edges.append(ExecutionEdge(coordinator, p, f"{phase}:fanout"))
        for p in participants:
            edges.append(ExecutionEdge(p, coordinator, f"{phase}:fanin"))
    elif topology is FanoutTopology.RING:
        for i in range(n):
            nxt = participants[(i + 1) % n]
            edges.append(ExecutionEdge(participants[i], nxt, f"{phase}:ring_hop"))
    elif topology is FanoutTopology.MESH:
        for i in range(n):
            for j in range(n):
                if i != j:
                    edges.append(ExecutionEdge(participants[i], participants[j], f"{phase}:mesh"))
    elif topology is FanoutTopology.TREE:
        # Binary heap-style tree rooted at coordinator -> participants[0] -> children
        edges.append(ExecutionEdge(coordinator, participants[0], f"{phase}:tree_root"))
        for i in range(n):
            left = 2 * i + 1
            right = 2 * i + 2
            if left < n:
                edges.append(ExecutionEdge(participants[i], participants[left], f"{phase}:tree_down"))
            if right < n:
                edges.append(ExecutionEdge(participants[i], participants[right], f"{phase}:tree_down"))
        edges.append(ExecutionEdge(participants[0], coordinator, f"{phase}:tree_up"))
    return tuple(edges)


def build_execution_plan(
    selection: TopologySelection,
    participants: Sequence[str],
    *,
    coordinator: str = "coordinator",
) -> TopologyPlan:
    """Build a deterministic round-by-round communication plan from a verified selection."""
    cleaned = tuple(str(p).strip() for p in participants if str(p).strip())
    if not cleaned:
        raise TopologySSOTError("Execution plan requires at least one participant")
    if len(set(cleaned)) != len(cleaned):
        raise TopologySSOTError("Execution plan participants must be unique")
    if selection.topology in (FanoutTopology.RING, FanoutTopology.MESH) and len(cleaned) < 2:
        raise TopologySSOTError(
            f"Topology '{selection.topology.value}' requires at least 2 participants, got {len(cleaned)}"
        )

    rounds: list[TopologyRoundPlan] = []
    # Round 0: initial proposal fan-out
    rounds.append(
        TopologyRoundPlan(
            round_index=0,
            phase="proposal",
            edges=_round_edges(selection.topology, coordinator, cleaned, "proposal"),
        )
    )
    # Rounds 1..critique_rounds: protocol-specific critique/debate rounds
    for r_idx in range(1, selection.critique_rounds + 1):
        phase = f"{selection.debate_protocol.value}_round_{r_idx}"
        rounds.append(
            TopologyRoundPlan(
                round_index=r_idx,
                phase=phase,
                edges=_round_edges(selection.topology, coordinator, cleaned, phase),
            )
        )

    return TopologyPlan(
        selection=selection,
        coordinator=coordinator,
        participants=cleaned,
        rounds=tuple(rounds),
    )


def audit_ssot_source(path: str | Path) -> dict[str, Any]:
    """Audit a TOML SSOT file for MAO-08 council topology & debate readiness."""
    p = Path(path)
    with p.open("rb") as fh:
        parsed = tomllib.load(fh)

    section_name, table = extract_council_section(parsed)
    present_topology = any(k in table and not _is_empty_value(table[k]) for k in _TOPOLOGY_KEYS)
    present_protocol = _PROTOCOL_KEY in table and not _is_empty_value(table[_PROTOCOL_KEY])
    present_rounds = _ROUNDS_KEY in table and table[_ROUNDS_KEY] is not None

    missing: list[str] = []
    if not present_topology:
        missing.append("fanout_topology|topology")
    if not present_protocol:
        missing.append(_PROTOCOL_KEY)
    if not present_rounds:
        missing.append(_ROUNDS_KEY)

    return {
        "path": str(p),
        "section": section_name,
        "existing_keys": sorted(table.keys()),
        "missing_mao08_keys": missing,
        "mao08_ready": not missing,
    }
