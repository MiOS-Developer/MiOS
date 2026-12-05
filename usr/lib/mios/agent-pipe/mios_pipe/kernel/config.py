# AI-hint: Pure config-constant + SSOT-reader layer extracted from server.py (refactor WS R1).
# AI-doc: usr/share/doc/mios/manual/kernel.md

from __future__ import annotations

import logging
import os

log = logging.getLogger("mios-agent-pipe")

def _toml_section(section: str) -> dict:
    """Layered <section> table from mios.toml (vendor <- /etc <- ~/.config)
    or from PostgreSQL config tables (behind the db_authoritative sentinel)."""
    try:
        import sys
        # Resolve beside this module so a checkout cannot import an older
        # installed DB/TOML implementation merely because the host has MiOS.
        lib_path = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", "..", ".."))
        if lib_path not in sys.path:
            sys.path.insert(0, lib_path)
        import mios_db_config
        out = mios_db_config.section(None, section) or {}
    except Exception as e:
        log.warning("Failed to load overlay config section %s: %s", section, e)
        out = {}

    def _xpand(v):
        if isinstance(v, str):
            return os.path.expandvars(v) if "$" in v else v
        if isinstance(v, dict):
            return {k: _xpand(x) for k, x in v.items()}
        if isinstance(v, list):
            return [_xpand(x) for x in v]
        return v
    return _xpand(out)

def _model_slug(name) -> str:
    return "-".join(str(name or "").replace("_", " ").replace("-", " ").split()).casefold()

def is_agent_alias(requested, section=None) -> bool:
    """True when a client names the MiOS agent itself, not a model a lane serves.

    GET /v1/models advertises [owui].model_id ("mios-ai") under the display name
    [ai].agent_model ("MiOS AI"). Clients send back either one, so both select the
    configured backend model. Any other name stays an exact, caller-chosen model.
    """
    section = section or _toml_section
    wanted = _model_slug(requested)
    return bool(wanted) and wanted in {
        _model_slug((section("ai") or {}).get("agent_model")),
        _model_slug((section("owui") or {}).get("model_id"))}

def _cfg_num(table: dict, env: str, key: str, default, cast=int):
    """Resolve a numeric tunable: env override -> table[key] -> literal default.
    Preserves a legit 0 (unlike a bare `or` chain)."""
    v = os.environ.get(env)
    if v not in (None, ""):
        try:
            return cast(v)
        except (ValueError, TypeError):
            pass
    v = table.get(key)
    if v is not None:
        try:
            return cast(v)
        except (ValueError, TypeError):
            pass
    return default

def _dispatch_toml() -> dict:
    """Layered [dispatch] table from mios.toml (vendor <- /etc <- ~/.config)
    or from PostgreSQL config tables (behind the db_authoritative sentinel)."""
    try:
        import sys
        # Resolve beside this module so a checkout cannot import an older
        # installed DB/TOML implementation merely because the host has MiOS.
        lib_path = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", "..", ".."))
        if lib_path not in sys.path:
            sys.path.insert(0, lib_path)
        import mios_db_config
        return mios_db_config.section(None, "dispatch") or {}
    except Exception as e:
        log.warning("Failed to load overlay config for dispatch: %s", e)
        return {}

_DISPATCH_TOML = _dispatch_toml()

def _dispatch_num(env: str, key: str, default, cast=int):
    """env override -> mios.toml [dispatch].<key> -> default; keeps a legitimate 0."""
    return _cfg_num(_DISPATCH_TOML, env, key, default, cast)

PORT = int(os.environ.get("MIOS_PORTS_AGENT_PIPE", "8700"))
# MIOS_PORTS_MCP to the same value) then the [ports].mcp SSOT table. NO literal
MCP_SERVER_PORT = _cfg_num(_toml_section("ports"), "MIOS_PORTS_MCP", "mcp", None)
_LIGHT_BASE = "http://localhost:" + (os.environ.get("MIOS_PORTS_LLM_LIGHT") or "8500")
BACKEND = (os.environ.get("MIOS_AGENT_PIPE_BACKEND")
           or (_LIGHT_BASE + "/v1"
               if (os.environ.get("MIOS_AGENT_PIPE_BACKEND_LIGHT") or "").strip().lower()
                  in {"1", "true", "yes", "on"}
               else f"http://localhost:{os.environ.get('MIOS_PORTS_HERMES', '8720')}/v1")).rstrip("/")
_BACKEND_IS_LIGHT = (
    (os.environ.get("MIOS_AGENT_PIPE_BACKEND_LIGHT") or "").strip().lower()
    in {"1", "true", "yes", "on"}
    and not (os.environ.get("MIOS_AGENT_PIPE_BACKEND") or "").strip())
BACKEND_MODEL = (os.environ.get("MIOS_AGENT_PIPE_BACKEND_MODEL")
                 or os.environ.get("MIOS_AI_MODEL")   # WS-0B: ONE owned key = [ai].model
                 or "hermes-agent")
_BACKEND_HOSTPORT = BACKEND.split("://")[-1].split("/")[0]
# MIOS_AGENT_PIPE_BACKEND is repointed at a keyless local lane (mios-llm-light on
_HERMES_ENDPOINT = (os.environ.get("MIOS_HERMES_ENDPOINT")
                    or _toml_section("hermes").get("endpoint")
                    or f"http://localhost:{os.environ.get('MIOS_PORTS_HERMES', '8720')}/v1").rstrip("/")
_HERMES_WORKER_ENDPOINT = (os.environ.get("MIOS_AGENTS_HERMES_ENDPOINT")
                           or _toml_section("agents").get("hermes", {}).get("endpoint")
                           or f"http://localhost:{os.environ.get('MIOS_PORTS_HERMES', '8720')}/v1").rstrip("/")
_AUTH_HOSTPORTS = {
    _BACKEND_HOSTPORT,
    _HERMES_ENDPOINT.split("://")[-1].split("/")[0],
    _HERMES_WORKER_ENDPOINT.split("://")[-1].split("/")[0],
}

_AGENT_AUTH_BY_HOSTPORT: dict = {}

CLIENT_TOOLS_PASSTHROUGH = os.environ.get(
    "MIOS_AGENT_PIPE_CLIENT_TOOLS_PASSTHROUGH", "true"
).strip().lower() in {"1", "true", "yes", "on"}
_TOOL_BACKEND = os.environ.get(
    "MIOS_AGENT_PIPE_TOOL_BACKEND", _LIGHT_BASE + "/v1").rstrip("/")
_TOOL_BACKEND_MODEL = os.environ.get(
    "MIOS_AGENT_PIPE_TOOL_BACKEND_MODEL", "granite4.1:8b")
_TOOL_BACKEND_HEAVY = (os.environ.get("MIOS_AGENT_PIPE_TOOL_BACKEND_HEAVY")
                       or _toml_section("nodes").get("local-heavy", {}).get("endpoint")
                       or f"http://localhost:{os.environ.get('MIOS_PORTS_LLM_HEAVY', '8520')}/v1").rstrip("/")
_TOOL_BACKEND_HEAVY_MODEL = os.environ.get(
    "MIOS_AGENT_PIPE_TOOL_BACKEND_HEAVY_MODEL", "mios-heavy")
_HEAVY_PROBE_TTL = float(os.environ.get("MIOS_AGENT_PIPE_HEAVY_PROBE_TTL", "30"))

_INGRESS_KEY = os.environ.get("MIOS_AGENT_PIPE_INGRESS_KEY", "").strip()

# MIOS_STACK_MODEL; embeddings + vision keep their own. Every reasoning stage
_STACK_MODEL = (os.environ.get("MIOS_STACK_MODEL")        # explicit per-deploy override
                or os.environ.get("MIOS_AI_MODEL")        # WS-0B: ONE owned key = [ai].model (install.env)
                or "granite4.1:8b")  # served brain on :8500 (gemma4:12b retired -> 404;)
_MICRO_MODEL = (os.environ.get("MIOS_MICRO_MODEL")
                or _toml_section("ai").get("micro_model")
                or _STACK_MODEL)
_MICRO_ENDPOINT = (os.environ.get("MIOS_MICRO_ENDPOINT")
                   or _toml_section("ai").get("micro_endpoint")
                   or _LIGHT_BASE + "/v1").rstrip("/")
_MICRO_BASE = (_MICRO_ENDPOINT[:-3].rstrip("/")
               if _MICRO_ENDPOINT.endswith("/v1") else _MICRO_ENDPOINT)

_LIGHT_LANE = os.environ.get("MIOS_LLM_CPU_ENDPOINT",
                             _LIGHT_BASE).rstrip("/")  # mios-llm-light (WS-0B: one owned port key)
# TLS verification on reachability probes; insecure is opt-in. Probes degrade
# open, so an unverifiable peer reads as down, never as a crash.
PROBE_VERIFY_TLS = os.environ.get(
    "MIOS_SECURITY_PROBE_VERIFY_TLS", "true").lower() not in {"false", "0", "no"}
ROUTER_ENABLED = os.environ.get("MIOS_AGENT_PIPE_ROUTER_ENABLED",
                                "true").lower() not in {"false", "0", "no"}
ROUTER_MODEL = os.environ.get("MIOS_AGENT_PIPE_ROUTER_MODEL", _MICRO_MODEL)
ROUTER_ENDPOINT = os.environ.get(
    "MIOS_AGENT_PIPE_ROUTER_ENDPOINT", _LIGHT_LANE
).rstrip("/")
ROUTER_TIMEOUT_S = int(os.environ.get("MIOS_AGENT_PIPE_ROUTER_TIMEOUT_S", "30"))
ROUTER_MAX_TOKENS = int(os.environ.get("MIOS_AGENT_PIPE_ROUTER_MAX_TOKENS", "200"))

PLANNER_ENABLED = os.environ.get(
    "MIOS_AGENT_PIPE_PLANNER_ENABLED", "true",
).lower() not in {"false", "0", "no"}
PLANNER_MODEL = os.environ.get(
    "MIOS_AGENT_PIPE_PLANNER_MODEL", _STACK_MODEL,   # gemma4:12b entire-stack
)
PLANNER_ENDPOINT = os.environ.get(
    "MIOS_AGENT_PIPE_PLANNER_ENDPOINT", _LIGHT_BASE,
).rstrip("/")
PLANNER_TIMEOUT_S = int(os.environ.get(
    "MIOS_AGENT_PIPE_PLANNER_TIMEOUT_S", "30"))
PLANNER_MAX_TOKENS = int(os.environ.get(
    "MIOS_AGENT_PIPE_PLANNER_MAX_TOKENS", "1536"))
PLANNER_MAX_NODES = int(os.environ.get(
    "MIOS_AGENT_PIPE_PLANNER_MAX_NODES", "8"))
PLANNER_REFLEXION_CAP = int(os.environ.get(
    "MIOS_AGENT_PIPE_PLANNER_REFLEXION_CAP", "2"))

_ROUTER_SYSTEM = (
    "You are the MiOS router (Agentic-OS layer 1). Classify the "
    "user prompt into ONE of three actions and emit JSON ONLY.\n"
    "\n"
    "Actions:\n"
    '  "dispatch": the prompt maps to ONE MiOS verb call. Emit\n'
    '              {"action":"dispatch","tool":"<name>",'
    '"args":{...},"reason":"<short>"}\n'
    '  "chat":     conversational (greeting/thanks/question with\n'
    '              no system effect). Emit\n'
    '              {"action":"chat","reply":"<your reply>"}\n'
    '  "agent":    multi-step / research / unclear / needs\n'
    '              several tools. Emit\n'
    '              {"action":"agent","reason":"<short>"}\n'
    "\n"
    "Rules:\n"
    "- `dispatch` only when ONE verb solves it.\n"
    "- A WRITE verb is the right pick whenever the user asks for a\n"
    "  system effect (open/close/focus/move). NEVER pick a READ verb\n"
    "  when the user clearly wants an effect.\n"
    "- Position defaults to \"default\" (golden+16:10 centered); set\n"
    "  explicitly only when the user named a side.\n"
    "- `chat` for greetings, thanks, one-sentence clarification.\n"
    "  REASON -> PLAN -> DELEGATE meta-rule: an 'open / find / install /\n"
    "  launch / use X' intent NEVER routes to `chat`. The downstream\n"
    "  agent has to fan out across discovery surfaces before deciding\n"
    "  if X exists -- pick `agent` so it can do that. Refusing as 'not\n"
    "  installed' without running any probe first is a defect.\n"
    "- `agent` for N>1 tools, web research, install, file editing,\n"
    "  general knowledge questions, conversational follow-through,\n"
    "  ANY 'open / find / install / launch / use' intent.\n"
    "  MiOS-Agent is both an Agentic-OS AND a generalized AI agent.\n"
    "- Write `reply` fields in ENGLISH by default; use another language\n"
    "  only if the user's own message is clearly written in it.\n"
    "- Output JSON ONLY -- no preamble, no markdown, no commentary."
)

REFINE_ENABLED = os.environ.get(
    "MIOS_REFINE_ENABLE", "true",
).lower() not in {"false", "0", "no"}
REFINE_MODEL = os.environ.get("MIOS_REFINE_MODEL", _STACK_MODEL)
REFINE_ENDPOINT = os.environ.get(
    "MIOS_REFINE_ENDPOINT", _LIGHT_BASE,  # mios-llm-light (WS-0B: one owned port key)
).rstrip("/")
REFINE_TIMEOUT_S = int(os.environ.get("MIOS_REFINE_TIMEOUT_SECONDS", "30"))
REFINE_ATTEMPTS = int(os.environ.get("MIOS_REFINE_ATTEMPTS", "2"))
REFINE_MAX_TOKENS = int(os.environ.get("MIOS_REFINE_MAX_TOKENS", "700"))
REFINE_BYPASS_CHARS = int(os.environ.get("MIOS_REFINE_BYPASS_CHARS", "24"))
REFINE_KEEP_ALIVE = os.environ.get("MIOS_REFINE_KEEP_ALIVE", "30m")

_REFLECT_TOML = _toml_section("reflect") or {}
JUDGE_EXAMPLES = os.environ.get(
    "MIOS_REFLECT_JUDGE_EXAMPLES",
    _REFLECT_TOML.get("judge_examples", "a punt, refusal, 'I cannot', or 'where to look'")
)

POLISH_ENABLED = os.environ.get(
    "MIOS_POLISH_ENABLE", "true",
).lower() not in {"false", "0", "no"}
POLISH_MODEL = os.environ.get("MIOS_POLISH_MODEL", _STACK_MODEL)
POLISH_ENDPOINT = os.environ.get(
    "MIOS_POLISH_ENDPOINT", _LIGHT_BASE,  # mios-llm-light (WS-0B: one owned port key)
).rstrip("/")
POLISH_TIMEOUT_S = int(os.environ.get("MIOS_POLISH_TIMEOUT_SECONDS", "15"))
POLISH_MAX_TOKENS = int(os.environ.get("MIOS_POLISH_MAX_TOKENS", "800"))

_COUNCIL_TOML = _toml_section("agent_pipe.council") or _toml_section("council") or {}

def _cfg_bool(table: dict, env: str, key: str, default: bool) -> bool:
    """Resolve a boolean tunable: env override -> table[key] -> literal default.
    Truthy set matches the rest of the config layer (1/true/yes/on)."""
    v = os.environ.get(env)
    if v not in (None, ""):
        return v.strip().lower() in {"1", "true", "yes", "on"}
    v = table.get(key)
    if v is not None:
        return str(v).strip().lower() in {"1", "true", "yes", "on"}
    return default

COUNCIL_DIVERSITY_GATE = _cfg_bool(
    _COUNCIL_TOML, "MIOS_COUNCIL_DIVERSITY_GATE", "diversity_gate", False)
COUNCIL_DIVERSITY_THRESHOLD = _cfg_num(
    _COUNCIL_TOML, "MIOS_COUNCIL_DIVERSITY_THRESHOLD", "diversity_threshold",
    0.92, cast=float)
COUNCIL_AGGREGATOR_BYPASS = _cfg_bool(
    _COUNCIL_TOML, "MIOS_COUNCIL_AGGREGATOR_BYPASS", "aggregator_bypass", False)
COUNCIL_AGGREGATOR_BYPASS_THRESHOLD = _cfg_num(
    _COUNCIL_TOML, "MIOS_COUNCIL_AGGREGATOR_BYPASS_THRESHOLD",
    "aggregator_bypass_threshold", 0.95, cast=float)

_DRIFT_MONITOR_TOML = _toml_section("drift_monitor") or {}
DRIFT_MONITOR_ENABLED = _cfg_bool(
    _DRIFT_MONITOR_TOML, "MIOS_DRIFT_MONITOR_ENABLE", "enable", False)
DRIFT_MONITOR_THRESHOLD = _cfg_num(
    _DRIFT_MONITOR_TOML, "MIOS_DRIFT_MONITOR_THRESHOLD", "threshold", 0.2, cast=float)
DRIFT_MONITOR_WINDOW = int(_cfg_num(
    _DRIFT_MONITOR_TOML, "MIOS_DRIFT_MONITOR_WINDOW", "window", 200, cast=float))
DRIFT_MONITOR_MIN_SAMPLES = int(_cfg_num(
    _DRIFT_MONITOR_TOML, "MIOS_DRIFT_MONITOR_MIN_SAMPLES", "min_samples", 30, cast=float))
DRIFT_MONITOR_AXES = [str(a) for a in (_DRIFT_MONITOR_TOML.get("axes") or [])]

_CONSENSUS_TOML = _toml_section("consensus") or {}
CONSENSUS_ENABLED = _cfg_bool(
    _CONSENSUS_TOML, "MIOS_CONSENSUS_ENABLE", "enable", False)
CONSENSUS_THRESHOLD = _cfg_num(
    _CONSENSUS_TOML, "MIOS_CONSENSUS_THRESHOLD", "threshold", 0.5, cast=float)
CONSENSUS_MIN_LANES = int(_cfg_num(
    _CONSENSUS_TOML, "MIOS_CONSENSUS_MIN_LANES", "min_lanes", 2, cast=float))
CONSENSUS_TIMEOUT_S = _cfg_num(
    _CONSENSUS_TOML, "MIOS_CONSENSUS_TIMEOUT_S", "timeout_s", 20.0, cast=float)
CONSENSUS_WEIGHT_FLOOR = _cfg_num(
    _CONSENSUS_TOML, "MIOS_CONSENSUS_WEIGHT_FLOOR", "weight_floor", 0.1, cast=float)
CONSENSUS_RRF_K = int(_cfg_num(
    _CONSENSUS_TOML, "MIOS_CONSENSUS_RRF_K", "rrf_k", 60, cast=float))
# Each lane is {name, endpoint, model, weight}; endpoint/model empty means
# "the refine lane", so a panel can be declared without repeating its address.
CONSENSUS_LANES = [d for d in (_CONSENSUS_TOML.get("lanes") or []) if isinstance(d, dict)]

_PGVECTOR_TOML = _toml_section("pgvector") or {}
# Postgres is the agent plane's SOLE datastore since the WS-A3 cutover, so
# "enabled and backed by postgres" IS "primary". These were referenced from
# server.py without ever being defined -- see manual ch54.
_PG_ENABLED = _cfg_bool(_PGVECTOR_TOML, "MIOS_PGVECTOR_ENABLE", "enable", True)
_PG_PRIMARY = _PG_ENABLED and str(
    os.environ.get("MIOS_PG_BACKEND")
    or _PGVECTOR_TOML.get("db_backend", "postgres")).strip().lower() == "postgres"

_MEMORY_TOML = _toml_section("memory") or {}
MEMORY_CONSOLIDATE_ENABLED = _cfg_bool(
    _MEMORY_TOML, "MIOS_MEMORY_CONSOLIDATE", "consolidate", True)
MEMORY_CONSOLIDATE_INTERVAL_S = int(_cfg_num(
    _MEMORY_TOML, "MIOS_MEMORY_CONSOLIDATE_INTERVAL_S",
    "consolidate_interval_s", 3600, cast=float))
MEMORY_CONSOLIDATE_MAX_GROUPS = int(_cfg_num(
    _MEMORY_TOML, "MIOS_MEMORY_CONSOLIDATE_MAX_GROUPS",
    "consolidate_max_groups", 200, cast=float))
KV_SLOT_PERSIST = (
    os.environ.get("MIOS_KV_SLOT_PERSIST", "").strip().lower() in {"1", "true", "yes"}
    or str(_MEMORY_TOML.get("kv_slot_persist", "true")).strip().lower() in {"1", "true", "yes", "on"}
)

def portal_post_toml(content_type: str, body: bytes):
    """A POST /portal/config body's TOML: raw, or miosd's lossless JSON envelope
    {"toml": "<text>"}; None for a malformed envelope."""
    if content_type.split(";")[0].strip().lower() != "application/json":
        return body.decode("utf-8")
    import json
    try:
        envelope = json.loads(body.decode("utf-8"))
    except ValueError as e:
        log.warning("Invalid JSON posted to /portal/config: %s", e)
        return None
    toml_text = envelope.get("toml") if isinstance(envelope, dict) else None
    return toml_text if isinstance(toml_text, str) else None
