# AI-hint: Pure config-constant + SSOT-reader layer extracted from server.py (refactor WS R1).
# AI-doc: usr/share/doc/mios/manual/kernel.md

from __future__ import annotations

import logging
import math
import os
import re
from typing import Any, Callable, NamedTuple, Optional, TypeVar

from pydantic import BaseModel, ConfigDict

from mios_pipe.errors import MiosConfigError, locate_key

log = logging.getLogger("mios-agent-pipe")

_T = TypeVar("_T")


def _parse_bool_flag(raw: Any, default: bool = False) -> bool:
    if raw is None:
        return default
    if isinstance(raw, bool):
        return raw
    return str(raw).strip().lower() in {"1", "true", "yes"}


def _read_port(ports: dict[str, Any], env_key: str, key: str) -> Optional[int]:
    raw = env_str(env_key) or ports.get(key)
    if raw is None or str(raw).strip() == "":
        return None
    try:
        return int(raw)
    except (TypeError, ValueError):
        return None


class MiosKernelSettings(BaseModel):
    """Typed settings model for kernel/config (ROADMAP #1765): defaults -> TOML -> env
    precedence with deterministic MIOS_* env projection matching userenv.sh."""

    model_config = ConfigDict(extra="allow")
    ai_agent_model: str = ""
    owui_model_id: str = ""
    ports_agent_pipe: Optional[int] = None
    ports_llm_light: Optional[int] = None
    ports_llm_heavy: Optional[int] = None
    ports_hermes: Optional[int] = None
    security_api_require_auth: bool = False

    @classmethod
    def from_ssot(
        cls,
        section_loader: Callable[[str], dict[str, Any]] | None = None,
    ) -> "MiosKernelSettings":
        loader = section_loader or _toml_section
        ai = loader("ai") or {}
        owui = loader("owui") or {}
        ports = loader("ports") or {}
        sec = loader("security") or {}
        auth_env = env_str("MIOS_API_REQUIRE_AUTH")
        auth_val = (
            _parse_bool_flag(auth_env, False)
            if auth_env != ""
            else _parse_bool_flag(sec.get("api_require_auth"), False)
        )
        return cls(
            ai_agent_model=env_str("MIOS_AI_AGENT_MODEL") or str(ai.get("agent_model") or ""),
            owui_model_id=env_str("MIOS_OWUI_MODEL_ID") or str(owui.get("model_id") or ""),
            ports_agent_pipe=_read_port(ports, "MIOS_PORTS_AGENT_PIPE", "agent_pipe"),
            ports_llm_light=_read_port(ports, "MIOS_PORTS_LLM_LIGHT", "llm_light"),
            ports_llm_heavy=_read_port(ports, "MIOS_PORTS_LLM_HEAVY", "llm_heavy"),
            ports_hermes=_read_port(ports, "MIOS_PORTS_HERMES", "hermes"),
            security_api_require_auth=auth_val,
        )

    def to_mios_env(self) -> dict[str, str]:
        out: dict[str, str] = {
            "MIOS_API_REQUIRE_AUTH": "true" if self.security_api_require_auth else "false",
        }
        if self.ai_agent_model:
            out["MIOS_AI_AGENT_MODEL"] = self.ai_agent_model
        if self.owui_model_id:
            out["MIOS_OWUI_MODEL_ID"] = self.owui_model_id
        if self.ports_agent_pipe is not None:
            out["MIOS_PORTS_AGENT_PIPE"] = str(self.ports_agent_pipe)
        if self.ports_llm_light is not None:
            out["MIOS_PORTS_LLM_LIGHT"] = str(self.ports_llm_light)
        if self.ports_llm_heavy is not None:
            out["MIOS_PORTS_LLM_HEAVY"] = str(self.ports_llm_heavy)
        if self.ports_hermes is not None:
            out["MIOS_PORTS_HERMES"] = str(self.ports_hermes)
        return out

_HEX_COLOR = re.compile(r"#[0-9A-Fa-f]{6}")
_UNEXPANDED_ENV = re.compile(r"^\$\{[^}]+\}$")
_MISSING = object()


def _config_diagnostic_context(section: str, key: str, value):
    """Return the highest-precedence source file/span that supplied a value."""
    try:
        import mios_toml

        for path in reversed(mios_toml.layer_paths()):
            if not path or not os.path.isfile(path):
                continue
            with open(path, "r", encoding="utf-8") as source_file:
                source = source_file.read()
            layer = mios_toml._load_one(path)
            current = mios_toml.section(layer, section)
            for part in key.split("."):
                current = current.get(part, _MISSING) if isinstance(current, dict) else _MISSING
            if current != value:
                continue

            span = locate_key(source, section, key)
            parts = key.split(".")
            if span is None:
                for split in range(len(parts) - 1, 0, -1):
                    nested = ".".join((section, *parts[:split]))
                    span = locate_key(source, nested, parts[split])
                    if span is not None:
                        break
            if span is None and len(parts) > 1:
                span = locate_key(source, section, parts[0])
            return source, path, span
    except Exception as error:
        log.debug("Unable to locate config source for [%s].%s (%s)",
                  section, key, type(error).__name__)
    return "", "", None

def _validate_colors(table: dict[str, Any], source: str = "", path: str = "", prefix: str = "") -> None:
    """Raise a spanned MiosConfigError for the first [colors] value that is not #RRGGBB."""
    for k, v in table.items():
        if isinstance(v, dict):
            _validate_colors(v, source, path, prefix + k + ".")
        elif not (isinstance(v, str) and _HEX_COLOR.fullmatch(v)):
            diagnostic_source, diagnostic_path, span = _config_diagnostic_context(
                "colors", prefix + k, v)
            if span is None and source:
                span = locate_key(source, "colors", prefix + k)
            raise MiosConfigError(
                f"malformed color value {v!r}", section="colors", key=prefix + k,
                span=span, source=diagnostic_source or source,
                path=diagnostic_path or path,
                help="use a #RRGGBB hex string, e.g. \"#425780\"")

def env_str(key: str, default: str = "") -> str:
    """Typed environment read: unset -> default (returned verbatim); set -> value
    with surrounding quotes stripped (EnvironmentFile-style 'x' / "x").
    Replaces the removed global os.environ wrapper; strips at the read site only."""
    val = os.environ.get(key)
    if val is None:
        return default
    return val.strip("'\"")


def _toml_section(section: str) -> dict[str, Any]:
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
        import mios_toml
        try:
            import tomllib as _toml
        except ImportError:  # py < 3.11
            import tomli as _toml  # type: ignore
        parse_errors = (mios_toml.LayerError, _toml.TOMLDecodeError)
    except Exception as e:
        log.warning("Failed to load overlay config section %s (%s)", section, type(e).__name__)
        return {}

    try:
        out = mios_db_config.section(None, section) or {}
    except MiosConfigError:
        raise
    except parse_errors as e:
        log.warning("Failed to load overlay config section %s (%s)", section, type(e).__name__)
        raise MiosConfigError(
            f"could not resolve configuration section [{section}]",
            section=section,
            help=f"check the layered [{section}] mios.toml configuration and resolver state",
        ) from e
    except KeyError:
        # Minimal/mocked configs may lack [ports].pgvector while [ai].db_authoritative
        # defaults True, causing DB login resolution to raise KeyError before falling
        # back to TOML. Fall back to layered TOML and degrade open if unavailable.
        try:
            out = mios_toml.section(mios_toml.load_merged(), section) or {}
        except MiosConfigError:
            raise
        except parse_errors as e:
            log.warning("Failed to load overlay config section %s (%s)", section, type(e).__name__)
            raise MiosConfigError(
                f"could not resolve configuration section [{section}]",
                section=section,
                help=f"check the layered [{section}] mios.toml configuration and resolver state",
            ) from e
        except Exception as e:
            log.warning("Failed to load overlay config section %s (%s)", section, type(e).__name__)
            out = {}
    except Exception as e:
        log.warning("Failed to load overlay config section %s (%s)", section, type(e).__name__)
        out = {}

    if section == "colors" and out:
        _validate_colors(out)

    def _xpand(v):
        if isinstance(v, str):
            return os.path.expandvars(v) if "$" in v else v
        if isinstance(v, dict):
            return {k: _xpand(x) for k, x in v.items()}
        if isinstance(v, list):
            return [_xpand(x) for x in v]
        return v
    return _xpand(out)

def _model_slug(name: Any) -> str:
    return "-".join(str(name or "").replace("_", " ").replace("-", " ").split()).casefold()

def is_agent_alias(requested: Any, section: Optional[Callable[[str], dict[str, Any]]] = None) -> bool:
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

def _cfg_num(table: dict[str, Any], env: str, key: str, default: _T, cast: Callable[[Any], _T] = int, section: str = "") -> _T:
    """Resolve a numeric tunable: env override -> table[key] -> literal default.
    Preserves a legit 0 (unlike a bare `or` chain)."""
    v = env_str(env)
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
            if section:
                source, path, span = _config_diagnostic_context(section, key, v)
                raise MiosConfigError(
                    f"{key} = {v!r} is not a valid {getattr(cast, '__name__', 'number')}",
                    section=section, key=key, span=span, source=source, path=path,
                    help=f"set [{section}].{key} to a {getattr(cast, '__name__', 'number')} or remove it")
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

def _effective_env(key: str) -> str:
    """Read env var, treating unset/blank/unexpanded '${...}' placeholders as absent."""
    val = env_str(key).strip()
    if not val or _UNEXPANDED_ENV.fullmatch(val):
        return ""
    return val


def ssot_port(key: str, env_key: str, *, legacy_env: str = "", ports: dict | None = None) -> int:
    """Resolve a [ports] TCP port: canonical env -> legacy alias env -> [ports].<key> (+ stack_id*10000).
    Ignores unexpanded systemd '${...}' placeholders; raises MiosConfigError if unresolvable."""
    for name in (env_key, legacy_env):
        if not name:
            continue
        raw = _effective_env(name)
        if raw:
            try:
                p = int(raw)
                if 1 <= p <= 65535:
                    return p
            except ValueError:
                pass
    tbl = _toml_section("ports") if ports is None else (ports or {})
    raw_port = tbl.get(key)
    if isinstance(raw_port, int) and not isinstance(raw_port, bool):
        stack = tbl.get("stack_id", 0)
        if not isinstance(stack, int) or isinstance(stack, bool) or stack < 0:
            stack = 0
        resolved = raw_port + stack * 10000
        if 1 <= resolved <= 65535:
            return resolved
    source, path, span = _config_diagnostic_context("ports", key, raw_port)
    raise MiosConfigError(
        f"ports.{key} is missing or not a valid TCP port",
        section="ports", key=key, span=span, source=source, path=path,
        help=f"set [ports].{key} in mios.toml or export {env_key}",
    )


def agent_pipe_port(ports: dict | None = None) -> int:
    """Resolve agent-pipe port: MIOS_PORTS_AGENT_PIPE -> MIOS_PORT_AGENT_PIPE -> [ports].agent_pipe."""
    return ssot_port(
        "agent_pipe", "MIOS_PORTS_AGENT_PIPE",
        legacy_env="MIOS_PORT_AGENT_PIPE", ports=ports,
    )


PORT = agent_pipe_port()
# MIOS_PORTS_MCP to the same value) then the [ports].mcp SSOT table. NO literal
MCP_SERVER_PORT = _cfg_num(_toml_section("ports"), "MIOS_PORTS_MCP", "mcp", None, section="ports")
_LIGHT_BASE = "http://localhost:" + (env_str("MIOS_PORTS_LLM_LIGHT") or "8500")
BACKEND = (env_str("MIOS_AGENT_PIPE_BACKEND")
           or (_LIGHT_BASE + "/v1"
               if (env_str("MIOS_AGENT_PIPE_BACKEND_LIGHT") or "").strip().lower()
                  in {"1", "true", "yes", "on"}
               else f"http://localhost:{env_str('MIOS_PORTS_HERMES', '8720')}/v1")).rstrip("/")
_BACKEND_IS_LIGHT = (
    (env_str("MIOS_AGENT_PIPE_BACKEND_LIGHT") or "").strip().lower()
    in {"1", "true", "yes", "on"}
    and not (env_str("MIOS_AGENT_PIPE_BACKEND") or "").strip())
BACKEND_MODEL = (env_str("MIOS_AGENT_PIPE_BACKEND_MODEL")
                 or env_str("MIOS_AI_MODEL")   # WS-0B: ONE owned key = [ai].model
                 or "hermes-agent")
_BACKEND_HOSTPORT = BACKEND.split("://")[-1].split("/")[0]
# MIOS_AGENT_PIPE_BACKEND is repointed at a keyless local lane (mios-llm-light on
_HERMES_ENDPOINT = (env_str("MIOS_HERMES_ENDPOINT")
                    or _toml_section("hermes").get("endpoint")
                    or f"http://localhost:{env_str('MIOS_PORTS_HERMES', '8720')}/v1").rstrip("/")
_HERMES_WORKER_ENDPOINT = (env_str("MIOS_AGENTS_HERMES_ENDPOINT")
                           or _toml_section("agents").get("hermes", {}).get("endpoint")
                           or f"http://localhost:{env_str('MIOS_PORTS_HERMES', '8720')}/v1").rstrip("/")
_AUTH_HOSTPORTS = {
    _BACKEND_HOSTPORT,
    _HERMES_ENDPOINT.split("://")[-1].split("/")[0],
    _HERMES_WORKER_ENDPOINT.split("://")[-1].split("/")[0],
}

_AGENT_AUTH_BY_HOSTPORT: dict = {}

CLIENT_TOOLS_PASSTHROUGH = env_str(
    "MIOS_AGENT_PIPE_CLIENT_TOOLS_PASSTHROUGH", "true"
).strip().lower() in {"1", "true", "yes", "on"}
_TOOL_BACKEND = env_str(
    "MIOS_AGENT_PIPE_TOOL_BACKEND", _LIGHT_BASE + "/v1").rstrip("/")
_TOOL_BACKEND_MODEL = env_str(
    "MIOS_AGENT_PIPE_TOOL_BACKEND_MODEL", "granite4.1:8b")
_TOOL_BACKEND_HEAVY = (env_str("MIOS_AGENT_PIPE_TOOL_BACKEND_HEAVY")
                       or _toml_section("nodes").get("local-heavy", {}).get("endpoint")
                       or f"http://localhost:{env_str('MIOS_PORTS_LLM_HEAVY', '8520')}/v1").rstrip("/")
_TOOL_BACKEND_HEAVY_MODEL = env_str(
    "MIOS_AGENT_PIPE_TOOL_BACKEND_HEAVY_MODEL", "mios-heavy")
_HEAVY_PROBE_TTL = float(env_str("MIOS_AGENT_PIPE_HEAVY_PROBE_TTL", "30"))

_INGRESS_KEY = env_str("MIOS_AGENT_PIPE_INGRESS_KEY", "").strip()

# MIOS_STACK_MODEL; embeddings + vision keep their own. Every reasoning stage
_STACK_MODEL = (env_str("MIOS_STACK_MODEL")        # explicit per-deploy override
                or env_str("MIOS_AI_MODEL")        # WS-0B: ONE owned key = [ai].model (install.env)
                or "granite4.1:8b")  # served brain on :8500 (gemma4:12b retired -> 404;)
_MICRO_MODEL = (env_str("MIOS_MICRO_MODEL")
                or _toml_section("ai").get("micro_model")
                or _STACK_MODEL)
_MICRO_ENDPOINT = (env_str("MIOS_MICRO_ENDPOINT")
                   or _toml_section("ai").get("micro_endpoint")
                   or _LIGHT_BASE + "/v1").rstrip("/")
_MICRO_BASE = (_MICRO_ENDPOINT[:-3].rstrip("/")
               if _MICRO_ENDPOINT.endswith("/v1") else _MICRO_ENDPOINT)

_LIGHT_LANE = env_str("MIOS_LLM_CPU_ENDPOINT",
                             _LIGHT_BASE).rstrip("/")  # mios-llm-light (WS-0B: one owned port key)
# TLS verification on reachability probes; insecure is opt-in. Probes degrade
# open, so an unverifiable peer reads as down, never as a crash.
PROBE_VERIFY_TLS = env_str(
    "MIOS_SECURITY_PROBE_VERIFY_TLS", "true").lower() not in {"false", "0", "no"}
ROUTER_ENABLED = env_str("MIOS_AGENT_PIPE_ROUTER_ENABLED",
                                "true").lower() not in {"false", "0", "no"}
ROUTER_MODEL = env_str("MIOS_AGENT_PIPE_ROUTER_MODEL", _MICRO_MODEL)
ROUTER_ENDPOINT = env_str(
    "MIOS_AGENT_PIPE_ROUTER_ENDPOINT", _LIGHT_LANE
).rstrip("/")
ROUTER_TIMEOUT_S = int(env_str("MIOS_AGENT_PIPE_ROUTER_TIMEOUT_S", "30"))
ROUTER_MAX_TOKENS = int(env_str("MIOS_AGENT_PIPE_ROUTER_MAX_TOKENS", "200"))

# [routing] keys read by the layer-1 classifiers (mios_pipe/routing/classify.py:
# classify_intent and _route_domain). Each key resolves from its canonical env
# name (install.env), then the resolver's alias env name, then the layered
# mios.toml [routing] table. A layer that holds an unusable value is logged and
# skipped. When no layer is usable, the legacy default applies, so a bad value
# can neither crash the plane nor take effect.
_ROUTING_TOML = _toml_section("routing") or {}

def _routing_value(key: str, envs: tuple, accept):
    """The first usable [routing].<key>: each name in envs, then the table.
    accept(raw) returns the resolved value, or None to reject raw. An empty env
    value counts as unset. Returns None when no layer is usable."""
    layers = [(name, env_str(name)) for name in envs]
    layers.append(("[routing]." + key, _ROUTING_TOML.get(key)))
    for where, raw in layers:
        if raw is None or (where in envs and not str(raw).strip()):
            continue
        value = accept(raw)
        if value is not None:
            return value
        log.warning("routing: rejected %s=%r; falling back to the next layer "
                    "or the legacy default", where, raw)
    return None

def _accept_timeout_s(raw):
    """A positive, finite number of seconds; bools are not numbers here."""
    if isinstance(raw, bool):
        return None
    try:
        value = float(raw)
    except (TypeError, ValueError):
        return None
    return value if math.isfinite(value) and value > 0 else None

def _accept_ctx_tokens(raw):
    """A positive whole token count: the domain mios-model-router accepts for
    this key, so the two consumers agree on what is valid. Digits must be ASCII:
    "²".isdigit() is True but int("²") raises, which the router does not guard."""
    if isinstance(raw, bool):
        return None
    if isinstance(raw, int):
        return raw if raw > 0 else None
    text = str(raw).strip()
    if not (text.isascii() and text.isdigit()):
        return None
    return int(text) if int(text) > 0 else None

_BYPASS_MODES = ("model", "off")

def _accept_bypass_mode(raw):
    """One of _BYPASS_MODES, case- and whitespace-insensitive."""
    if not isinstance(raw, str):
        return None
    value = raw.strip().lower()
    return value if value in _BYPASS_MODES else None

# [routing].prefilter_classify_timeout_s: the HTTP budget, in seconds, of each
# layer-1 classify call. None means no usable value, and each call keeps its
# legacy budget (ROUTER_TIMEOUT_S for classify_intent, PLANNER_TIMEOUT_S for
# _route_domain). A classify that runs out of time degrades open: no verdict.
PREFILTER_CLASSIFY_TIMEOUT_S = _routing_value(
    "prefilter_classify_timeout_s",
    ("MIOS_ROUTING_PREFILTER_CLASSIFY_TIMEOUT_S", "MIOS_PREFILTER_CLASSIFY_TIMEOUT_S"),
    _accept_timeout_s)

# [routing].router_ctx: the context window, in tokens, that mios-model-router
# advertises for every logical model. Here it caps how much of the user's turn
# the classifiers send: half the window at a worst case of one character per
# token, never more than the legacy 2000-character head and never under 256
# characters. At the shipped 16384 the cap is the legacy 2000; it only shrinks
# for a window under 4000 tokens. No usable value restores the legacy cap.
_ROUTER_CTX_DEFAULT = 16384
_CLASSIFY_INPUT_CHARS_LEGACY = 2000
_CLASSIFY_INPUT_CHARS_FLOOR = 256
ROUTER_CTX = _routing_value(
    "router_ctx", ("MIOS_ROUTING_ROUTER_CTX", "MIOS_ROUTER_CTX"),
    _accept_ctx_tokens) or _ROUTER_CTX_DEFAULT
PREFILTER_CLASSIFY_INPUT_CHARS = max(
    _CLASSIFY_INPUT_CHARS_FLOOR,
    min(_CLASSIFY_INPUT_CHARS_LEGACY, ROUTER_CTX // 2))

# [routing].prefilter_conversational_bypass_mode: whether a conversational
# verdict (refined intent "chat") may skip the agent pipeline. Read by
# mios_pipe/routing/router.py (Router.route, the live decision every chat turn
# passes through) and by classify_intent. "model" trusts the verdict, which is
# the legacy behaviour and the shipped value. "off" turns every "chat" verdict
# into "agent". Any other value is rejected and the legacy "model" applies.
PREFILTER_CONVERSATIONAL_BYPASS_MODE = _routing_value(
    "prefilter_conversational_bypass_mode",
    ("MIOS_ROUTING_PREFILTER_CONVERSATIONAL_BYPASS_MODE",
     "MIOS_PREFILTER_CONVERSATIONAL_BYPASS_MODE"),
    _accept_bypass_mode) or "model"

PLANNER_ENABLED = env_str(
    "MIOS_AGENT_PIPE_PLANNER_ENABLED", "true",
).lower() not in {"false", "0", "no"}
PLANNER_MODEL = env_str(
    "MIOS_AGENT_PIPE_PLANNER_MODEL", _STACK_MODEL,   # gemma4:12b entire-stack
)
PLANNER_ENDPOINT = env_str(
    "MIOS_AGENT_PIPE_PLANNER_ENDPOINT", _LIGHT_BASE,
).rstrip("/")
PLANNER_TIMEOUT_S = int(env_str(
    "MIOS_AGENT_PIPE_PLANNER_TIMEOUT_S", "30"))
PLANNER_MAX_TOKENS = int(env_str(
    "MIOS_AGENT_PIPE_PLANNER_MAX_TOKENS", "1536"))
PLANNER_MAX_NODES = int(env_str(
    "MIOS_AGENT_PIPE_PLANNER_MAX_NODES", "8"))
PLANNER_REFLEXION_CAP = int(env_str(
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

REFINE_ENABLED = env_str(
    "MIOS_REFINE_ENABLE", "true",
).lower() not in {"false", "0", "no"}
REFINE_MODEL = env_str("MIOS_REFINE_MODEL", _STACK_MODEL)
REFINE_ENDPOINT = env_str(
    "MIOS_REFINE_ENDPOINT", _LIGHT_BASE,  # mios-llm-light (WS-0B: one owned port key)
).rstrip("/")
REFINE_TIMEOUT_S = int(env_str("MIOS_REFINE_TIMEOUT_SECONDS", "30"))
REFINE_ATTEMPTS = int(env_str("MIOS_REFINE_ATTEMPTS", "2"))
REFINE_MAX_TOKENS = int(env_str("MIOS_REFINE_MAX_TOKENS", "700"))
REFINE_BYPASS_CHARS = int(env_str("MIOS_REFINE_BYPASS_CHARS", "24"))
REFINE_KEEP_ALIVE = env_str("MIOS_REFINE_KEEP_ALIVE", "30m")

_REFLECT_TOML = _toml_section("reflect") or {}
JUDGE_EXAMPLES = env_str(
    "MIOS_REFLECT_JUDGE_EXAMPLES",
    _REFLECT_TOML.get("judge_examples", "a punt, refusal, 'I cannot', or 'where to look'")
)

POLISH_ENABLED = env_str(
    "MIOS_POLISH_ENABLE", "true",
).lower() not in {"false", "0", "no"}
POLISH_MODEL = env_str("MIOS_POLISH_MODEL", _STACK_MODEL)
POLISH_ENDPOINT = env_str(
    "MIOS_POLISH_ENDPOINT", _LIGHT_BASE,  # mios-llm-light (WS-0B: one owned port key)
).rstrip("/")
POLISH_TIMEOUT_S = int(env_str("MIOS_POLISH_TIMEOUT_SECONDS", "15"))
POLISH_MAX_TOKENS = int(env_str("MIOS_POLISH_MAX_TOKENS", "800"))

_COUNCIL_TOML = _toml_section("agent_pipe.council") or _toml_section("council") or {}

def _cfg_bool(table: dict, env: str, key: str, default: bool) -> bool:
    """Resolve a boolean tunable: env override -> table[key] -> literal default.
    Truthy set matches the rest of the config layer (1/true/yes/on)."""
    v = env_str(env)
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
    env_str("MIOS_PG_BACKEND")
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
    env_str("MIOS_KV_SLOT_PERSIST", "").strip().lower() in {"1", "true", "yes"}
    or str(_MEMORY_TOML.get("kv_slot_persist", "true")).strip().lower() in {"1", "true", "yes", "on"}
)

def quote_key(k: str) -> str:
    import re
    if re.match(r"^[A-Za-z0-9_-]+$", k):
        return k
    escaped = k.replace("\\", "\\\\").replace('"', '\\"').replace("\n", "\\n")
    return f'"{escaped}"'

def _toml_inline(v) -> str:
    """v in TOML inline syntax; arrays nest and may hold inline tables."""
    import datetime
    if isinstance(v, bool):
        return str(v).lower()
    if isinstance(v, (int, float)):
        return str(v)
    if isinstance(v, str):
        return '"' + v.replace("\\", "\\\\").replace('"', '\\"').replace("\n", "\\n") + '"'
    if isinstance(v, (datetime.datetime, datetime.date, datetime.time)):
        return v.isoformat()
    if isinstance(v, list):
        return "[" + ", ".join(_toml_inline(x) for x in v) + "]"
    if isinstance(v, dict):
        return "{ " + ", ".join(f"{quote_key(k)} = {_toml_inline(x)}" for k, x in v.items()) + " }"
    raise TypeError(f"Unsupported list item type: {type(v)}")

def to_toml(d: dict, prefix: list = None) -> str:
    import datetime
    if prefix is None:
        prefix = []

    lines = []

    for k, v in sorted(d.items()):
        if isinstance(v, dict):
            continue
        if isinstance(v, list) and len(v) > 0 and isinstance(v[0], dict):
            continue

        k_str = quote_key(k)
        if isinstance(v, bool):
            lines.append(f"{k_str} = {str(v).lower()}")
        elif isinstance(v, (int, float)):
            lines.append(f"{k_str} = {v}")
        elif isinstance(v, str):
            escaped = v.replace("\\", "\\\\").replace('"', '\\"').replace("\n", "\\n")
            lines.append(f'{k_str} = "{escaped}"')
        elif isinstance(v, (datetime.datetime, datetime.date, datetime.time)):
            lines.append(f"{k_str} = {v.isoformat()}")
        elif isinstance(v, list):
            lines.append(f"{k_str} = {_toml_inline(v)}")
        elif v is None:
            continue
        else:
            raise TypeError(f"Unsupported TOML type: {type(v)}")

    for k, v in sorted(d.items()):
        if isinstance(v, dict):
            new_prefix = prefix + [k]
            sect_name = ".".join(quote_key(p) for p in new_prefix)
            lines.append(f"\n[{sect_name}]")
            lines.append(to_toml(v, new_prefix))

    for k, v in sorted(d.items()):
        if isinstance(v, list) and len(v) > 0 and isinstance(v[0], dict):
            new_prefix = prefix + [k]
            sect_name = ".".join(quote_key(p) for p in new_prefix)
            for item in v:
                lines.append(f"\n[[{sect_name}]]")
                lines.append(to_toml(item, new_prefix))

    return "\n".join(lines)

def _validate_max_bytes() -> int:
    """[portal].config_max_body_bytes from the layered mios.toml -- the same
    ceiling miosd's config server enforces. Unresolvable raises (fail closed)."""
    import sys
    here = os.path.dirname(os.path.abspath(__file__))
    for d in ("/usr/lib/mios", os.path.normpath(os.path.join(here, "..", "..", ".."))):
        if os.path.isfile(os.path.join(d, "mios_toml.py")) and d not in sys.path:
            sys.path.insert(0, d)
    import mios_toml
    return int(mios_toml.get("portal", "config_max_body_bytes"))

_VALIDATE_CRITICAL_SECTIONS = ("identity", "ports")

def validate_config(toml_text: str, live_config: dict = None):
    errors: list = []

    try:
        size = len(toml_text.encode("utf-8"))
    except Exception:
        size = len(toml_text or "")
    try:
        max_bytes = _validate_max_bytes()
    except Exception:  # noqa: BLE001 -- no ceiling resolved: refuse
        log.warning("Portal configuration safety cap unavailable")
        return (False, ["[portal].config_max_body_bytes did not resolve"])
    if size > max_bytes:
        return (False, [f"Config too large: {size} bytes exceeds the "
                        f"{max_bytes}-byte safety cap ([portal].config_max_body_bytes)."])

    try:
        import tomllib as _toml
    except ImportError:
        import tomli as _toml  # type: ignore
    try:
        parsed = _toml.loads(toml_text)
    except Exception:
        log.warning("Configuration TOML parse failed")
        return (False, ["Invalid TOML syntax"])

    live = live_config if isinstance(live_config, dict) else {}
    for sec in _VALIDATE_CRITICAL_SECTIONS:
        live_sec = live.get(sec)
        if isinstance(live_sec, dict) and live_sec:
            new_sec = parsed.get(sec)
            if not isinstance(new_sec, dict) or not new_sec:
                errors.append(
                    f"Refusing to drop critical [{sec}] section -- it is "
                    f"present in the live config and losing it bricks the deploy.")

    identity = parsed.get("identity")
    if isinstance(identity, dict) and "mios_user" in identity:
        mu = identity.get("mios_user")
        if not isinstance(mu, str) or not mu.strip():
            errors.append("[identity].mios_user must be a non-empty string.")

    ports = parsed.get("ports")
    if isinstance(ports, dict):
        for k, v in ports.items():
            if k == "stack_id":
                continue
            if isinstance(v, (dict, list)):
                continue  # nested table -- not a port scalar; leave it alone
            if isinstance(v, bool) or not isinstance(v, int):
                errors.append(
                    f"[ports].{k} must be an integer 1-65535.")
            elif not (1 <= v <= 65535):
                errors.append(
                    f"[ports].{k} is out of the valid 1-65535 range.")

    return (len(errors) == 0, errors)

def _scalar_kind(v):
    if isinstance(v, bool):
        return "boolean"
    if isinstance(v, int):
        return "integer"
    if isinstance(v, float):
        return "number"
    if isinstance(v, str):
        return "string"
    return None

def _key_lines(toml_text: str) -> dict:
    """Map 'section.key' -> 1-based line of its assignment, so an error can name where the bad value is."""
    import re
    lines, section = {}, ""
    for n, raw in enumerate(toml_text.splitlines(), 1):
        t = raw.strip()
        m = re.match(r"^\[\[?\s*([^\]]+?)\s*\]\]?\s*(#.*)?$", t)
        if m:
            section = m.group(1).replace('"', "").replace(" ", "")
            lines.setdefault(section, n)
            continue
        m = re.match(r"^([A-Za-z0-9_.\-\"]+)\s*=", t)
        if m:
            key = m.group(1).replace('"', "")
            lines.setdefault(f"{section}.{key}" if section else key, n)
    return lines

def config_field_errors(toml_text: str, live_config: dict = None) -> list:
    """Schema-check a Portal config write; every error is {field, line, message}.

    Typed rules: [identity].mios_user a non-empty string, [ports].* integers 1-65535.
    Every other scalar keeps the type of the live value it replaces (a string never
    lands where the live config holds an integer or boolean)."""
    try:
        import tomllib as _toml
    except ImportError:
        import tomli as _toml  # type: ignore
    try:
        parsed = _toml.loads(toml_text)
    except Exception:
        return []  # syntax is validate_config's refusal, not a field error
    lines = _key_lines(toml_text)
    live = live_config if isinstance(live_config, dict) else {}
    out: list = []

    def add(path, msg):
        out.append({"field": path, "line": lines.get(path) or lines.get(path.rsplit(".", 1)[0]), "message": msg})

    def walk(node, ref, prefix):
        for k, v in node.items():
            path = f"{prefix}.{k}" if prefix else str(k)
            r = ref.get(k) if isinstance(ref, dict) else None
            if isinstance(v, dict):
                walk(v, r if isinstance(r, dict) else {}, path)
                continue
            kind, want = _scalar_kind(v), _scalar_kind(r)
            if prefix == "ports" and path != "ports.stack_id" and not isinstance(v, list):
                if kind != "integer":
                    add(path, "must be an integer 1-65535")
                elif not 1 <= v <= 65535:
                    add(path, "is out of the valid 1-65535 range")
            elif path == "identity.mios_user":
                if kind != "string" or not v.strip():
                    add(path, "must be a non-empty string")
            elif kind and want and kind != want and not (kind == "integer" and want == "number"):
                add(path, f"must be a {want}, not a {kind}")

    walk(parsed, live, "")
    return out

# What miosd's GET /portal/config serves in place of every secret value.
REDACTED = "<redacted>"

UNRESOLVED_REFUSAL = ("Refusing the save: the current config did not resolve, so it cannot be"
                      " diffed or its <redacted> markers restored; nothing was written")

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

class TiersUnresolved(RuntimeError):
    """The tiers a save diffs against, or restores its REDACTED markers from,
    did not resolve: write_user_config refuses and writes nothing."""

def _ascii_eq(a: str, b: str) -> bool:
    return a.encode("utf-8").lower() == b.encode("utf-8").lower()

def _redact_matches(value, secret_keys) -> None:
    if isinstance(value, dict):
        for k, v in value.items():
            if k == "keys" and isinstance(v, list):
                continue
            if any(_ascii_eq(sk, k) or (sk.startswith("MIOS_") and _ascii_eq(sk[5:], k))
                   for sk in secret_keys):
                value[k] = REDACTED
            else:
                _redact_matches(v, secret_keys)
    elif isinstance(value, list):
        for item in value:
            _redact_matches(item, secret_keys)

def _redact_path(node, parts) -> None:
    """REDACT the value at a dotted path when it is present (never created); a segment
    that names an array of tables ([[autounattend.accounts]]) applies the rest to every row."""
    if isinstance(node, list):
        for row in node:
            _redact_path(row, parts)
    elif isinstance(node, dict) and parts[0] in node:
        if len(parts) == 1:
            node[parts[0]] = REDACTED
        else:
            _redact_path(node[parts[0]], parts[1:])

def redact_secrets(merged: dict) -> dict:
    """A copy of merged with each secret REDACTED exactly as miosd's GET does: the fixed
    table keys, every [security.secret_keys].paths dotted path (a bare name such as
    default_password is too common to match by key), then the `keys` name matches."""
    import copy
    out = copy.deepcopy(merged)
    for table, key in (("portal", "password"), ("portal", "secret"), ("ai", "api_key")):
        if isinstance(out.get(table), dict) and key in out[table]:
            out[table][key] = REDACTED
    security = out.get("security")
    secret_keys = security.get("secret_keys") if isinstance(security, dict) else None
    paths = secret_keys.get("paths") if isinstance(secret_keys, dict) else None
    for dotted in paths if isinstance(paths, list) else []:
        if isinstance(dotted, str) and dotted:
            _redact_path(out, dotted.split("."))
    keys = secret_keys.get("keys") if isinstance(secret_keys, dict) else None
    _redact_matches(out, [k for k in keys if isinstance(k, str)] if isinstance(keys, list) else [])
    return out

def has_redacted(value) -> bool:
    """True when value holds a REDACTED marker anywhere."""
    if isinstance(value, dict):
        return any(has_redacted(v) for v in value.values())
    if isinstance(value, list):
        return any(has_redacted(v) for v in value)
    return isinstance(value, str) and value == REDACTED

REDACTED_ARRAY_REFUSAL = (
    "Refusing the save: a redacted array was edited or cannot be matched to its "
    "destination layer. Reload or supply explicit values; nothing was written.")

class AmbiguousRedactedArray(ValueError):
    """An opaque array edit cannot identify the secrets it would restore."""

def _same_config_value(left, right) -> bool:
    """TOML equality without Python's bool/int or int/float coercions."""
    if type(left) is not type(right):
        return False
    if isinstance(left, dict):
        return left.keys() == right.keys() and all(
            _same_config_value(value, right[key]) for key, value in left.items())
    if isinstance(left, list):
        return len(left) == len(right) and all(
            _same_config_value(a, b) for a, b in zip(left, right))
    return left == right

def validate_redacted_arrays(posted, redacted_prefix) -> None:
    """Opaque arrays must be an unchanged echo of the destination prefix.

    Matching indexes cannot identify a secret after an insertion, reorder or
    edit. Compare the complete redacted array before the old restoration walk,
    including outer arrays with nested markers. Explicit marker-free arrays
    remain ordinary edits. This check neither mutates nor reveals either input.
    """
    if isinstance(posted, list) and has_redacted(posted):
        if not isinstance(redacted_prefix, list) or not _same_config_value(posted, redacted_prefix):
            raise AmbiguousRedactedArray(REDACTED_ARRAY_REFUSAL)
    elif isinstance(posted, dict):
        for key, value in posted.items():
            prefix = redacted_prefix.get(key) if isinstance(redacted_prefix, dict) else None
            validate_redacted_arrays(value, prefix)

def restore_redacted(posted, live):
    """Each REDACTED marker takes back the live value at its path, or is dropped
    where live has none. The input is not mutated."""
    if isinstance(posted, dict):
        out = {}
        for k, v in posted.items():
            has_live = isinstance(live, dict) and k in live
            if isinstance(v, str) and v == REDACTED:
                if has_live:
                    out[k] = live[k]
                continue
            out[k] = restore_redacted(v, live[k] if has_live else None)
        return out
    if isinstance(posted, list):
        out = []
        for i, item in enumerate(posted):
            has_live = isinstance(live, list) and i < len(live)
            if isinstance(item, str) and item == REDACTED:
                if has_live:
                    out.append(live[i])
                continue
            out.append(restore_redacted(item, live[i] if has_live else None))
        return out
    return posted

def _unparsed_layers(paths) -> list:
    """The layer files in paths that exist but do not parse as TOML."""
    try:
        import tomllib as _toml
    except ImportError:
        import tomli as _toml  # type: ignore
    bad = []
    for p in paths:
        if p and os.path.isfile(p):
            try:
                with open(p, "rb") as fh:
                    _toml.load(fh)
            except Exception:  # noqa: BLE001 -- any unreadable layer is unresolved
                bad.append(p)
    return bad

def operator_toggles_view(cfg: dict) -> dict:
    """{dotted: bool}: the [security.operator_tier] toggles as ROOT acts on them, from the
    file mios_credentials.publish_operator_toggles writes at <[paths].run_operator_toggles>;
    {} while none is readable. This uid never reads the operator tier itself."""
    import json
    path = str((cfg.get("paths") or {}).get("run_operator_toggles") or "")
    try:
        with open(path, encoding="utf-8") as fh:
            doc = json.load(fh)
    except (OSError, ValueError):
        return {}
    return {k: v for k, v in doc.items() if isinstance(v, bool)} if isinstance(doc, dict) else {}

def overlay_operator_toggles(merged: dict) -> dict:
    """A copy of merged showing each published operator toggle where merged declares its
    table, so GET /portal/config renders what root acts on (mios.html may have set it)."""
    import copy
    out = copy.deepcopy(merged)
    for dotted, value in operator_toggles_view(merged).items():
        *parents, leaf = dotted.split(".")
        node = out
        for part in parents:
            node = node.get(part) if isinstance(node, dict) else None
        if isinstance(node, dict):
            node[leaf] = value
    return out

def _take_operator_tier(cfg: dict, base_cfg: dict, live_config, mios_toml) -> dict:
    """The [security.operator_tier] keys this save changes, as {dotted: value} for the
    root helper. A credential value the operator typed (a non-empty string, not the
    REDACTED echo) is REMOVED from cfg -- it never lands in this process's own tier;
    an enable toggle is taken when it differs from what ROOT acts on (the published
    operator_toggles_view, else live_config) and stays in cfg, so the Portal's own
    view shows what was saved. The policy is vendor/host only."""
    policy = (base_cfg.get("security") or {}).get("operator_tier") or {}
    acted = operator_toggles_view(base_cfg)
    updates = {}
    for dotted in policy.get("values") or []:
        *parents, leaf = str(dotted).split(".")
        node = cfg
        for part in parents:
            node = node.get(part) if isinstance(node, dict) else None
        if not isinstance(node, dict) or leaf not in node:
            continue
        value = node.pop(leaf)
        if isinstance(value, str) and value and value != REDACTED:
            updates[str(dotted)] = value
    for pattern in policy.get("toggles") or []:
        for dotted in mios_toml._expand_toggle(base_cfg, str(pattern)):
            value = mios_toml._dotted_get(cfg, dotted)
            if live_config is None or not isinstance(value, bool):
                continue
            if value is not (acted[dotted] if dotted in acted else mios_toml._dotted_get(live_config, dotted)):
                updates[dotted] = value
    return updates

class LowerTiers(NamedTuple):
    """vendor..host.d merged, their files, and the person's own layer above them."""
    base: dict
    paths: list
    user: str
    user_d: str

def lower_tiers() -> LowerTiers:
    """What applies without the person's own layer. TiersUnresolved, or an empty base would copy every tier upward."""
    import sys
    if "/usr/lib/mios" not in sys.path:
        sys.path.insert(0, "/usr/lib/mios")
    base_cfg = {}
    try:
        import mios_toml
        vendor, vendor_d, host, host_d, user, user_d = mios_toml._tier_dirs()
        paths = ([vendor] + mios_toml._frags(vendor_d)
                 + [host] + mios_toml._frags(host_d))
        if _unparsed_layers(paths):
            raise TiersUnresolved("the lower tiers did not parse; nothing was written")
        for p in paths:
            mios_toml.deep_merge(base_cfg, mios_toml._load_one(p))
        # The posted config carries [ports] derived from [ports.categories]
        # (GET serves load_merged); derive the base the same way so a derived
        # value is not frozen into the user tier. miosd's save does the same.
        mios_toml.derive_ports(base_cfg)
    except Exception:  # noqa: BLE001
        raise TiersUnresolved("the tiers below the user tier did not resolve; nothing was written") from None
    return LowerTiers(base_cfg, paths, user, user_d)

def _only_saved_here(delta: dict, live, own: dict) -> dict:
    """delta without the values that are in use already and come from elsewhere (the environment, a fragment):
    a save of the whole configuration would copy them into the person's file."""
    out = {}
    for k, v in delta.items():
        have = isinstance(live, dict) and k in live
        mine = own[k] if isinstance(own, dict) and k in own else None
        if isinstance(v, dict) and have and isinstance(live[k], dict):
            sub = _only_saved_here(v, live[k], mine)
            if sub:
                out[k] = sub
        elif mine is not None or not have or not _same_config_value(v, live[k]):
            out[k] = v
    return out

def write_user_config(cfg: dict, dest_path: str = None, live_config: dict = None,
                      proof: str = "") -> None:
    """Atomically write what cfg changes over vendor..host.d to the user tier.

    cfg's REDACTED markers restore from vendor..host.d plus that user tier, so a
    secret stays in its own layer. TiersUnresolved, writing nothing: a tier does
    not parse, or live_config (the handler's merged load) is None.

    The operator credential and the enable toggles ([security.operator_tier]) are
    not this process's to keep: they are queued for the root helper
    (mios_credentials.inbox_submit, proved by `proof` -- the credential the Portal
    session logged in with), which merges them into the OPERATOR's user tier. A
    queue that fails refuses the whole save."""
    base_cfg, paths, user, user_d = lower_tiers()
    import mios_toml
    if dest_path is None:
        dest_path = user
    import copy
    cfg = copy.deepcopy(cfg)
    queued = _take_operator_tier(cfg, base_cfg, live_config, mios_toml)
    if has_redacted(cfg):
        unparsed = _unparsed_layers(paths + [user, dest_path] + mios_toml._frags(user_d))
        if live_config is None or unparsed:
            raise TiersUnresolved("the save carries REDACTED markers but the live config"
                                  " did not resolve; nothing was written")
        own = {}
        for p in paths + [dest_path]:
            mios_toml.deep_merge(own, mios_toml._load_one(p))
        validate_redacted_arrays(cfg, redact_secrets(own))
        cfg = restore_redacted(cfg, own)

    def _dict_diff(new_dict: dict, base_dict: dict) -> dict:
        diff = {}
        for k, v in new_dict.items():
            if k not in base_dict:
                diff[k] = v
            elif isinstance(v, dict) and isinstance(base_dict[k], dict):
                sub_diff = _dict_diff(v, base_dict[k])
                if sub_diff:
                    diff[k] = sub_diff
            elif not _same_config_value(v, base_dict[k]):
                diff[k] = v
        return diff

    delta_cfg = _only_saved_here(_dict_diff(cfg, base_cfg), live_config, mios_toml._load_one(dest_path))

    os.makedirs(os.path.dirname(dest_path), exist_ok=True)
    temp_path = dest_path + ".tmp"
    toml_str = to_toml(delta_cfg)
    fd = os.open(temp_path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w", encoding="utf-8", newline="\n") as f:
        f.write(toml_str)
    if queued:
        try:
            import mios_credentials
            name = mios_credentials.inbox_submit(base_cfg, queued, proof)
        except Exception as exc:  # noqa: BLE001 -- refuse the whole save, keep the tier
            os.unlink(temp_path)
            log.error("Refusing the save: the operator-tier keys (%s) could not be queued for the "
                      "root helper (%s)", ", ".join(sorted(queued)), type(exc).__name__)
            raise
        log.info("Queued %s for the operator tier (request %s)", ", ".join(sorted(queued)), name)
    os.replace(temp_path, dest_path)

    try:
        import mios_toml
        mios_toml.clear_cache()
    except Exception:
        pass
    try:
        import mios_db_config
        mios_db_config.clear_cache()
    except Exception:
        pass
