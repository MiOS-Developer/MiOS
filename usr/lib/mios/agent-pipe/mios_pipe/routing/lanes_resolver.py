# AI-hint: INFERENCE LANE-RESOLVER cluster extracted VERBATIM from server.py AI-related: ./server.py, ./mios_config.py, ./mios_lanes.py, ./tes...
# AI-doc: usr/share/doc/mios/manual/routing.md

from __future__ import annotations

import os
import logging

import mios_lanes   # WS-1 unified inference-lane resolver

from mios_config import (
    _TOOL_BACKEND,
    _TOOL_BACKEND_MODEL,
    _TOOL_BACKEND_HEAVY,
    _TOOL_BACKEND_HEAVY_MODEL,
    _HEAVY_PROBE_TTL,
    _toml_section,
)

log = logging.getLogger("mios-agent-pipe")

_get_client = None
_is_remote_endpoint = None

_INJECTED = frozenset((
    "_get_client", "_is_remote_endpoint",
))

def configure(**deps) -> None:
    """Inject server-side deps under their EXACT original names (one-way boundary).

    Called once from ``server.py`` after every injected symbol is defined. Each
    keyword equals the module global it sets.
    """
    g = globals()
    for _k, _v in deps.items():
        if _k in _INJECTED:
            g[_k] = _v

def _inference_headers(endpoint: str) -> dict:
    """Resolve only the selected destination's outbound credential.

    Start fresh for every destination so retries cannot carry another node's key.
    """
    from mios_pipe.access.authn import _apply_outbound_auth
    headers = {"Content-Type": "application/json"}
    _apply_outbound_auth(headers, endpoint)
    return headers


_gpu_state_cache = {"state": "AI_EXCLUSIVE", "ts": -1e9}

def get_gpu_arbiter_state() -> str:
    """Read the current GPU Arbiter state.
    Cached for 50ms TTL to prevent synchronous disk I/O thrashing during query routing storms.
    States: 'AI_EXCLUSIVE', 'DRAINING_SLEEP', 'VM_ATTACHED', 'RESTORING_AI'.
    """
    env_state = os.environ.get("MIOS_GPU_STATE")
    if env_state:
        return env_state.strip()
    import time as _t
    now = _t.monotonic()
    if (now - _gpu_state_cache["ts"]) < 0.050:
        return _gpu_state_cache["state"]
    state = "AI_EXCLUSIVE"
    for path in (
        os.environ.get("MIOS_GPU_STATE_FILE", "/run/mios/gpu-state"),
        "/run/mios-gpu-state",
        "/var/run/mios/gpu-state",
    ):
        try:
            if os.path.exists(path):
                with open(path, "r", encoding="utf-8") as f:
                    content = f.read().strip()
                if content:
                    state = content
                    break
        except Exception:
            pass
    _gpu_state_cache["state"] = state
    _gpu_state_cache["ts"] = now
    return state


_heavy_probe = {"ok": False, "ts": -1e9}

async def _heavy_lane_up() -> bool:
    """Is the selected canonical heavy engine serving the expected model right now? Cached for _HEAVY_PROBE_TTL s so we
    probe at most once per window, never per request."""
    if get_gpu_arbiter_state() != "AI_EXCLUSIVE":
        # Proactive gaming failover: heavy GPU is detached/sleeping
        return False
    import time as _t
    now = _t.monotonic()
    if (now - _heavy_probe["ts"]) < _HEAVY_PROBE_TTL:
        return _heavy_probe["ok"]
    ok = False
    try:
        client = await _get_client()
        r = await client.get(f"{_TOOL_BACKEND_HEAVY}/models", timeout=2.0,
                             headers=_inference_headers(_TOOL_BACKEND_HEAVY))
        ok = mios_lanes.serves_model(r, _TOOL_BACKEND_HEAVY_MODEL)
    except Exception:  # noqa: BLE001 -- any failure => heavy is down, use light
        ok = False
    _heavy_probe["ok"] = ok
    _heavy_probe["ts"] = now
    return ok

_LANE_RESOLVER = None

def _lane_resolver():
    global _LANE_RESOLVER
    if _LANE_RESOLVER is not None:
        return _LANE_RESOLVER
    try:
        _ai = _toml_section("ai")
    except Exception:  # noqa: BLE001 -- degrade to env/defaults
        _ai = {}
    heavy_engine = (os.environ.get("MIOS_AGENT_PIPE_HEAVY_ENGINE")
                    or str(_ai.get("heavy_engine", "vllm"))).strip()
    _vllm_url = (os.environ.get("MIOS_AGENT_PIPE_TOOL_BACKEND_VLLM")
                 or _toml_section("nodes").get("local-vllm", {}).get("endpoint")
                 or _TOOL_BACKEND_HEAVY).rstrip("/")
    _vllm_model = os.environ.get("MIOS_AGENT_PIPE_TOOL_BACKEND_VLLM_MODEL",
                                 _TOOL_BACKEND_HEAVY_MODEL)
    _cpu_port = os.environ.get("MIOS_PORTS_CPU_NODE", "8510")
    lanes = {
        "light":    mios_lanes.Lane("light",    _TOOL_BACKEND,       _TOOL_BACKEND_MODEL),
        "cpu_node": mios_lanes.Lane("cpu_node", f"http://localhost:{_cpu_port}/v1", _TOOL_BACKEND_MODEL),
        "sglang":   mios_lanes.Lane("sglang",   _TOOL_BACKEND_HEAVY, _TOOL_BACKEND_HEAVY_MODEL),
        "vllm":     mios_lanes.Lane("vllm",     _vllm_url,           _vllm_model),
        mios_lanes.HEAVY: mios_lanes.Lane(
            mios_lanes.HEAVY, _TOOL_BACKEND_HEAVY, _TOOL_BACKEND_HEAVY_MODEL),
    }
    chain = mios_lanes.build_chain(heavy_engine, lanes.keys())
    try:
        if str(_ai.get("remote_escalation", "off")).strip().lower() in {
                "on", "true", "1", "yes", "enforce"}:
            for _nname, _ncfg in (_toml_section("nodes") or {}).items():
                if not isinstance(_ncfg, dict):
                    continue
                _nep = str(_ncfg.get("endpoint") or "").strip().rstrip("/")
                if _nep and _is_remote_endpoint(_nep) and f"remote:{_nname}" not in lanes:
                    _lid = f"remote:{_nname}"
                    lanes[_lid] = mios_lanes.Lane(
                        _lid, _nep, str(_ncfg.get("model") or _TOOL_BACKEND_MODEL))
                    chain = chain + [_lid]   # trailing = lowest preference = escalation
    except Exception:  # noqa: BLE001 -- escalation is best-effort; never break lanes
        pass

    heavy_endpoints = {
        lanes[name].url.rstrip("/")
        for name in (mios_lanes.HEAVY, "sglang", "vllm")
    }

    async def _probe(url: str) -> bool:
        if get_gpu_arbiter_state() != "AI_EXCLUSIVE" and url.rstrip("/") in heavy_endpoints:
            return False
        client = await _get_client()
        r = await client.get(f"{url}/models", timeout=2.0,
                             headers=_inference_headers(url))
        if url.rstrip("/") in heavy_endpoints:
            expected = (_TOOL_BACKEND_HEAVY_MODEL if url.rstrip("/") == _TOOL_BACKEND_HEAVY.rstrip("/")
                        else _vllm_model)
            return mios_lanes.serves_model(r, expected)
        return r.status_code == 200

    _LANE_RESOLVER = mios_lanes.LaneResolver(
        lanes, {"heavy": chain, "tool": chain}, _probe,
        ttl=_HEAVY_PROBE_TTL,
        cooldown=float(os.environ.get("MIOS_AGENT_PIPE_LANE_COOLDOWN", "60")))
    try:
        log.info("lane resolver: heavy_engine=%s chain=%s", heavy_engine, chain)
    except Exception:  # noqa: BLE001
        pass
    return _LANE_RESOLVER

_cpu_proxy_cache = {
    "direct": False, "ts": -1e9, "ep": "",
    "peer_models": set(), "local_models": set(), "cpu_up": None,
}


def _cpu_node_base() -> str:
    port = (os.environ.get("MIOS_PORTS_CPU_NODE")
            or str((_toml_section("ports") or {}).get("cpu_node") or "")).strip()
    if not port:
        return ""
    return f"http://localhost:{port}/v1"


def is_cpu_node_endpoint(endpoint: str) -> bool:
    """True when `endpoint` targets the constrained local CPU node lane."""
    cpu_base = _cpu_node_base().rstrip("/").removesuffix("/v1")
    ep_base = str(endpoint or "").strip().rstrip("/").removesuffix("/chat/completions").rstrip("/").removesuffix("/v1")
    return bool(cpu_base and ep_base == cpu_base)


async def _should_bypass_light_cpu_proxy(endpoint: str, model: str) -> bool:
    """True when `endpoint` is the light llama-swap proxy and `model` is only served via peer cpu_node."""
    if str(os.environ.get("MIOS_AGENT_PIPE_DIRECT_CPU_PROXY", "1")).strip().lower() in {"0", "false", "no", "off"}:
        return False
    if _get_client is None or not str(model or "").strip():
        return False
    from mios_config import _LIGHT_BASE
    ep_base = str(endpoint or "").strip().rstrip("/").removesuffix("/chat/completions").rstrip("/").removesuffix("/v1")
    light_base = _LIGHT_BASE.rstrip("/")
    if not ep_base or ep_base != light_base:
        return False
    cpu_v1 = _cpu_node_base()
    if not cpu_v1:
        return False
    import time as _t
    now = _t.monotonic()
    if _cpu_proxy_cache.get("ep") == ep_base and (now - _cpu_proxy_cache["ts"]) < 30.0:
        peer_models = _cpu_proxy_cache.get("peer_models")
        local_models = _cpu_proxy_cache.get("local_models")
        if isinstance(peer_models, set) and isinstance(local_models, set):
            if model not in peer_models or model in local_models:
                return False
            if _cpu_proxy_cache.get("cpu_up") is not None:
                return bool(_cpu_proxy_cache["cpu_up"])
    direct = False
    peer_models: set = set()
    local_models: set = set()
    cpu_up = None
    try:
        client = await _get_client()
        r_light = await client.get(f"{light_base}/v1/models", timeout=1.5,
                                   headers=_inference_headers(light_base))
        if r_light.status_code == 200:
            data = (r_light.json() or {}).get("data") or []
            for item in data:
                if not isinstance(item, dict):
                    continue
                mid = str(item.get("id") or "")
                ls = ((item.get("meta") or {}).get("llamaswap") or {})
                if ls.get("type") == "peer" and ls.get("peerID") == "cpu-node":
                    if mid:
                        peer_models.add(mid)
                        if "/" in mid:
                            peer_models.add(mid.split("/", 1)[1])
                elif ls.get("type") != "peer":
                    if mid:
                        local_models.add(mid)
                    for alias in (ls.get("aliases") or []):
                        if isinstance(alias, str) and alias:
                            local_models.add(alias)
            has_peer = model in peer_models
            has_local = model in local_models
            if has_peer and not has_local:
                r_cpu = await client.get(f"{cpu_v1}/models", timeout=1.5,
                                         headers=_inference_headers(cpu_v1))
                cpu_up = (r_cpu.status_code == 200)
                direct = cpu_up
    except Exception:  # noqa: BLE001 -- degrade to configured floor
        direct = False
    _cpu_proxy_cache.update({
        "direct": direct, "ts": now, "ep": ep_base,
        "peer_models": peer_models, "local_models": local_models, "cpu_up": cpu_up,
    })
    return direct


async def _pick_tool_backend() -> tuple:
    """(url, model) for the client-tools loop -- delegated to the WS-1 unified lane
    resolver: the preferred heavy reasoner when reachable, else the other heavy lane,
    else the always-on light lane (with per-lane cooldown so a dead lane fails over,
    never 404s). Degrade-open: any resolver error falls back to the legacy heavy/light
    probe so the agentic surface never hard-fails."""
    gpu_state = get_gpu_arbiter_state()
    if gpu_state != "AI_EXCLUSIVE":
        # Proactive Zero-Latency Gaming Failover: GPU is not in AI_EXCLUSIVE mode
        # (e.g. DRAINING_SLEEP, VM_ATTACHED). Immediately route to light (:8500)
        # or cpu_node (:8510) without any probe timeouts or errors!
        log.info("GPU arbiter in state %s: zero-latency routing to light/cpu lane (%s)", gpu_state, _TOOL_BACKEND)
        if await _should_bypass_light_cpu_proxy(_TOOL_BACKEND, _TOOL_BACKEND_MODEL):
            return _cpu_node_base(), _TOOL_BACKEND_MODEL
        return _TOOL_BACKEND, _TOOL_BACKEND_MODEL

    try:
        lane = await _lane_resolver().pick("tool")
        if lane is not None:
            if await _should_bypass_light_cpu_proxy(lane.url, lane.model):
                return _cpu_node_base(), lane.model
            return lane.url, lane.model
    except Exception as _e:  # noqa: BLE001 -- degrade to the legacy probe
        log.debug("lane resolver failed (-> legacy pick): %s", _e)
    if await _heavy_lane_up():
        return _TOOL_BACKEND_HEAVY, _TOOL_BACKEND_HEAVY_MODEL
    if await _should_bypass_light_cpu_proxy(_TOOL_BACKEND, _TOOL_BACKEND_MODEL):
        return _cpu_node_base(), _TOOL_BACKEND_MODEL
    return _TOOL_BACKEND, _TOOL_BACKEND_MODEL


async def _pick_tool_backend_alternative(attempted):
    """One ready alternative from native routing policy, never a literal node.

    The resolver's probe retains GPU-arbiter and served-model checks. Fresh
    readiness here is bounded to recovery after an actual inference failure.
    """
    try:
        lane = await _lane_resolver().pick_alternative("tool", attempted)
        return lane.as_tuple() if lane is not None else None
    except Exception as exc:
        log.warning("tool backend alternative selection failed: %s", type(exc).__name__)
        return None


async def _pick_inference_backend(endpoint: str, model: str, *,
                                  endpoint_env=(), model_env=(),
                                  explicit_model: bool = False) -> tuple:
    """Use the shared ready-lane chain for automatic primary-brain inference.

    Stage-specific endpoint/model choices and raw API model IDs stay exact.
    The light endpoint remains the fallback, rather than pinning every stage to it.
    """
    base = endpoint.rstrip("/").removesuffix("/chat/completions").rstrip("/").removesuffix("/v1")
    original = (base + "/v1" if base else "", model)
    if explicit_model or any(str(os.environ.get(key) or "").strip()
                             for key in (*endpoint_env, *model_env)):
        if await _should_bypass_light_cpu_proxy(original[0], model):
            return _cpu_node_base(), model
        return original
    from mios_config import _STACK_MODEL
    floor = _TOOL_BACKEND.rstrip("/").removesuffix("/chat/completions").rstrip("/").removesuffix("/v1")
    if (base != floor or model not in {_TOOL_BACKEND_MODEL, _STACK_MODEL}
            or _get_client is None):
        return original
    try:
        return await _pick_tool_backend()
    except Exception as exc:
        log.warning("automatic inference selection failed; retaining configured floor: %s",
                    type(exc).__name__)
        return original

async def _pick_client_inference_backend(requested_model=None) -> tuple:
    """Resolve the public agent alias while preserving caller-selected model IDs."""
    from mios_config import BACKEND, BACKEND_MODEL
    agent_model = str((_toml_section("ai") or {}).get("agent_model") or "").strip()
    explicit_model = bool(requested_model and requested_model != agent_model)
    return await _pick_inference_backend(
        BACKEND, str(requested_model) if explicit_model else BACKEND_MODEL,
        endpoint_env=("MIOS_AGENT_PIPE_BACKEND",),
        model_env=("MIOS_AGENT_PIPE_BACKEND_MODEL",), explicit_model=explicit_model)


def _lane_resolver_current():
    """The live ``_LANE_RESOLVER`` singleton (None until first resolved). server.py's
    cluster-health route reads it through this getter because the global is REBOUND at
    runtime by ``_lane_resolver`` and so is unsafe to inject/re-import by value."""
    return _LANE_RESOLVER

def evaluate_output_quality(output: str) -> tuple:
    """Evaluate local output quality and determine if escalation is triggered via quality_gate."""
    from mios_pipe.routing.quality_gate import evaluate_quality
    return evaluate_quality(output)

