# AI-hint: INFERENCE LANE-RESOLVER cluster extracted VERBATIM from server.py AI-related: ./server.py, ./mios_config.py, ./mios_lanes.py, ./tes...
# AI-doc: usr/share/doc/mios/manual/routing.md

from __future__ import annotations

import asyncio
import os
import logging
import json
import math
from pathlib import Path
import re
import stat
import subprocess
import tempfile
import time
from urllib.parse import urlsplit

import mios_lanes   # WS-1 unified inference-lane resolver
import mios_native_sharing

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
_primary_status = None


def _primary_engine_policy() -> tuple[dict, str, str]:
    ai = _toml_section("ai") or {}
    if not isinstance(ai, dict):
        return {}, "", "invalid AI configuration"
    policy = ai.get("engine_policy") or {}
    if not isinstance(policy, dict):
        return {}, "", "invalid engine policy"
    selector = str(os.environ.get("MIOS_AGENT_PIPE_HEAVY_ENGINE")
                   or ai.get("heavy_engine") or "auto").strip().lower()
    if str(policy.get("primary") or "llamacpp").lower() != "llamacpp":
        return policy, selector, "primary engine policy requires llama.cpp"
    if selector == "light":
        return policy, selector, "light-only route explicitly selected"
    if selector not in {"auto", "llamacpp", "llamacpp-vulkan"}:
        return policy, selector, "deprecated or unsupported primary selector; migrate to auto/llamacpp"
    return policy, selector, ""


def _read_primary_receipt(path: str) -> dict:
    """Read only the producer's bounded, root-owned non-writable regular receipt."""
    if not isinstance(path, str) or not os.path.isabs(path):
        raise ValueError("invalid primary receipt path")
    parent = os.stat(os.path.dirname(path))
    if parent.st_uid != 0 or parent.st_mode & 0o022:
        raise ValueError("untrusted primary receipt directory")
    descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC | os.O_NONBLOCK)
    with os.fdopen(descriptor, "rb") as source:
        info = os.fstat(source.fileno())
        if not stat.S_ISREG(info.st_mode) or info.st_uid != 0 or info.st_mode & 0o022:
            raise ValueError("untrusted primary receipt ownership/type/mode")
        data = source.read(65537)
    if len(data) > 65536:
        raise ValueError("oversized primary receipt")
    payload = json.loads(data)
    if not isinstance(payload, dict):
        raise ValueError("invalid primary receipt object")
    return payload


def _check_receipt(payload, endpoint: str, model: str, policy: dict, selector: str) -> None:
    """Raise unless a machine's own runtime evidence binds this lane to a running native engine on a GPU."""
    if type(payload.get("schema")) is not int or payload["schema"] != 1 or payload.get("engine") != "llamacpp":
        raise ValueError("primary receipt does not prove llama.cpp")
    if payload.get("backend") not in {"cuda", "vulkan"}:
        raise ValueError("primary receipt has no supported native GPU backend")
    if selector == "llamacpp-vulkan" and payload["backend"] != "vulkan":
        raise ValueError("primary receipt does not prove the selected Vulkan backend")
    for field in ("native_gpu_layers", "native_gpu_buffer_bytes"):
        value = payload.get(field)
        if isinstance(value, bool) or not isinstance(value, int) or value <= 0:
            raise ValueError("primary receipt does not prove actual GPU offload")
    for field in ("container_id", "image_id", "actual_native_device"):
        if not isinstance(payload.get(field), str) or not payload[field].strip():
            raise ValueError("primary receipt is missing runtime identity")
    process = payload.get("process_id")
    if isinstance(process, bool) or not isinstance(process, int) or process <= 0:
        raise ValueError("primary receipt has no verified process")
    if not re.fullmatch(r"[0-9a-fA-F]{64}", str(payload.get("executable_sha256") or "")):
        raise ValueError("primary receipt has no native executable digest")
    if not re.fullmatch(r"[0-9a-fA-F]{40}", str(payload.get("source_commit") or "")):
        raise ValueError("primary receipt has no native source identity")
    aliases = payload.get("endpoint_aliases", [])
    if not isinstance(aliases, list) or any(not isinstance(item, str) for item in aliases):
        raise ValueError("primary receipt has invalid endpoint aliases")
    endpoints = [payload.get("endpoint"), *aliases]
    if (not all(isinstance(item, str) and item.startswith(("http://", "https://"))
                and "${" not in item for item in endpoints)
            or endpoint.rstrip("/") not in {item.rstrip("/") for item in endpoints}
            or payload.get("model") != model):
        raise ValueError("primary receipt does not bind this endpoint/model")
    captured, expires = payload.get("captured_unix_s"), payload.get("expires_unix_s")
    max_age = policy.get("primary_receipt_max_age_s", 120)
    if any(isinstance(value, bool) or not isinstance(value, (int, float))
           or not math.isfinite(value) for value in (captured, expires, max_age)):
        raise ValueError("primary receipt has invalid freshness bounds")
    now = time.time()
    if not (max_age > 0 and captured <= now < expires
            and now - captured <= max_age and 0 < expires - captured <= max_age):
        raise ValueError("primary receipt is stale or future-dated")


def _primary_heavy_verified() -> bool:
    """Engine identity comes from native runtime evidence, separately from /models."""
    global _primary_status
    try:
        policy, selector, reason = _primary_engine_policy()
        if reason:
            raise ValueError(reason)
        payload = _read_primary_receipt(policy.get("primary_receipt_file", "/run/mios/inference/primary-heavy.json"))
        _check_receipt(payload, _TOOL_BACKEND_HEAVY, _TOOL_BACKEND_HEAVY_MODEL, policy, selector)
        status = "verified native llama.cpp primary"
        verified = True
    except Exception as exc:  # noqa: BLE001 -- all missing/invalid runtime proof fails closed
        status = str(exc) if isinstance(exc, ValueError) else "primary runtime receipt unavailable"
        verified = False
    if _primary_status != status:
        _primary_status = status
        if verified:
            log.info("primary engine: %s", status)
        else:
            log.warning("primary heavy unavailable: %s; retaining light lane", status)
    return verified

async def _heavy_lane_up() -> bool:
    """Is the selected canonical heavy engine serving the expected model right now? Cached for _HEAVY_PROBE_TTL s so we
    probe at most once per window, never per request."""
    if not _primary_heavy_verified() or get_gpu_arbiter_state() != "AI_EXCLUSIVE":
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

_context: dict = {}  # lane address -> the context that its engine was started with


def _serves(url: str, reply, model: str) -> bool:
    """The lane serves this model; its answer also says how much text it can read."""
    if not mios_lanes.serves_model(reply, model):
        return False
    row = next(item for item in reply.json()["data"] if item.get("id") == model)
    _context[url.rstrip("/")] = (row.get("meta") or {}).get("n_ctx")
    return True


def is_compact_lane(endpoint: str) -> bool:
    """A processor, or a card whose whole context the full set of tools would nearly fill."""
    size = _context.get(str(endpoint or "").rstrip("/"))
    limit = (_toml_section("dispatch") or {}).get("compact_context") or 0
    return is_cpu_node_endpoint(endpoint) or bool(size and size <= limit)


def _peer_lanes() -> list:
    """The graphics cards of the other machines in [nodes.*], each with its memory in MB."""
    blades = _toml_section("blades") or {}
    lanes = []
    for name, node in (_toml_section("nodes") or {}).items():
        if (isinstance(node, dict) and node.get("lane") == "gpu" and node.get("enabled") is not False
                and node.get("model") and _is_remote_endpoint and _is_remote_endpoint(node.get("endpoint"))):
            memory = (blades.get(node.get("blade")) or {}).get("vram_budget_mb") or 0
            lanes.append((memory, mios_lanes.Lane("node:" + name, node["endpoint"].rstrip("/"), node["model"])))
    return lanes


def _signed_by(host: str, envelope) -> dict:
    """The receipt in a peer's envelope. Only the SSH host key that an administrator of this
    machine pinned for that address can have signed it, so nobody on the way can make one up."""
    path = Path(str(mios_native_sharing.config().get("ssh_known_hosts") or ""))
    keys = []
    for line in mios_native_sharing._protected(path).decode().splitlines():
        names, _, key = line.strip().partition(" ")
        if host in names.split(","):
            keys.append("peer " + key)
    if not keys:
        raise ValueError("no pinned host key for this peer")
    payload, signature = envelope["payload"].encode(), envelope["signature"]
    with tempfile.TemporaryDirectory(prefix="mios-peer-") as folder:
        allowed, signed = Path(folder, "allowed"), Path(folder, "signature")
        allowed.write_text("\n".join(keys) + "\n")
        signed.write_text(signature)
        subprocess.run(["ssh-keygen", "-Y", "verify", "-f", allowed, "-I", "peer",
                        "-n", "mios-primary-inference-v1", "-s", signed],
                       input=payload, capture_output=True, timeout=5, check=True)
    return json.loads(payload)


_PEER_AWAY: dict = {}    # lane id -> until when a machine that doesn't answer is left alone


async def _peer_ready(lane) -> bool:
    """A peer's lane counts only with its own signed receipt of the engine that runs there.
    The lane itself delivers it, so this needs no port that the lane does not already use."""
    if _PEER_AWAY.get(lane.id, 0) > time.monotonic():
        return False
    try:
        policy, _selector, _reason = _primary_engine_policy()
        client, address = await _get_client(), urlsplit(lane.url)
        headers = _inference_headers(lane.url)
        reply = await client.get(f"{address.scheme}://{address.netloc}/primary.json", timeout=2.0, headers=headers)
        if reply.status_code != 200 or len(reply.content) > mios_native_sharing.MAX_CARRIER_BYTES:
            raise ValueError("the peer delivers no receipt")
        receipt = await asyncio.to_thread(_signed_by, address.hostname, reply.json())
        # The receipt names the engine's own loopback address; the pinned key binds the machine.
        _check_receipt(receipt, f"http://127.0.0.1:{address.port}{address.path}", lane.model, policy, "auto")
        return _serves(lane.url, await client.get(f"{lane.url}/models", timeout=2.0, headers=headers), lane.model)
    except Exception as exc:  # noqa: BLE001 -- without proof the lane only advises
        log.info("%s cannot lead: %s", lane.id, exc if isinstance(exc, ValueError) else type(exc).__name__)
        if not isinstance(exc, ValueError):    # off or unreachable: not asked again for a minute, every question would wait for it
            _PEER_AWAY[lane.id] = time.monotonic() + 60
        return False


async def _busy(lane) -> bool:
    """True when every slot of the lane already answers somebody."""
    try:
        reply = await (await _get_client()).get(
            lane.url.removesuffix("/v1") + "/slots?fail_on_no_slot=1", timeout=1.0,
            headers=_inference_headers(lane.url))
        return reply.status_code == 503
    except Exception:  # noqa: BLE001 -- the engine does not say
        return False


_LANE_RESOLVER = None

def _lane_resolver():
    global _LANE_RESOLVER
    if _LANE_RESOLVER is not None:
        return _LANE_RESOLVER
    try:
        _ai = _toml_section("ai")
    except Exception:  # noqa: BLE001 -- degrade to env/defaults
        _ai = {}
    _policy, heavy_engine, policy_reason = _primary_engine_policy()
    if policy_reason:
        log.warning("primary heavy disabled: %s; profile value preserved (%s)", policy_reason, heavy_engine)
    if _policy.get("supplementary") == "sglang":
        log.warning("SGLang supplementary unavailable: fresh compatible local GPU proof and a separate endpoint are required")
    _cpu_port = os.environ.get("MIOS_PORTS_CPU_NODE", "8510")
    lanes = {
        "light":    mios_lanes.Lane("light",    _TOOL_BACKEND,       _TOOL_BACKEND_MODEL),
        "cpu_node": mios_lanes.Lane("cpu_node", f"http://localhost:{_cpu_port}/v1", _TOOL_BACKEND_MODEL),
        mios_lanes.HEAVY: mios_lanes.Lane(
            mios_lanes.HEAVY, _TOOL_BACKEND_HEAVY, _TOOL_BACKEND_HEAVY_MODEL),
    }
    from mios_pipe.scheduler.blades import local_blade_name
    here = (_toml_section("blades") or {}).get(local_blade_name()) or {}
    cards = [(here.get("vram_budget_mb", (_toml_section("dispatch") or {}).get("vram_budget_mb") or 0),
              lanes[mios_lanes.HEAVY])] if not policy_reason else []
    peers = _peer_lanes()
    lanes.update((lane.id, lane) for _, lane in peers)
    peer_urls = {lane.url: lane for _, lane in peers}
    # The largest card first, wherever it is; this machine's own one when they are equal.
    chain = [lane.id for _, lane in sorted(cards + peers, key=lambda row: -row[0])] + ["light"]
    try:
        if str(_ai.get("remote_escalation", "off")).strip().lower() in {
                "on", "true", "1", "yes", "enforce"}:
            # Generic OpenAI/served-model metadata does not prove a peer's engine: only
            # the graphics cards above, with their signed receipts, can lead.
            log.warning("remote primary escalation unavailable: independently verified peer engine receipts required")
    except Exception:  # noqa: BLE001 -- escalation is best-effort; never break lanes
        pass

    heavy_endpoints = {_TOOL_BACKEND_HEAVY.rstrip("/")}
    known_endpoints = {lane.url.rstrip("/") for lane in lanes.values()}

    async def _probe(url: str) -> bool:
        if url.rstrip("/") not in known_endpoints:
            return False
        if url in peer_urls:
            return await _peer_ready(peer_urls[url])
        if url.rstrip("/") in heavy_endpoints and not _primary_heavy_verified():
            return False
        if get_gpu_arbiter_state() != "AI_EXCLUSIVE" and url.rstrip("/") in heavy_endpoints:
            return False
        client = await _get_client()
        r = await client.get(f"{url}/models", timeout=2.0,
                             headers=_inference_headers(url))
        if url.rstrip("/") in heavy_endpoints:
            return _serves(url, r, _TOOL_BACKEND_HEAVY_MODEL)
        return r.status_code == 200

    _LANE_RESOLVER = mios_lanes.LaneResolver(
        lanes, {"heavy": chain, "tool": chain}, _probe,
        ttl=_HEAVY_PROBE_TTL,
        cooldown=float(os.environ.get("MIOS_AGENT_PIPE_LANE_COOLDOWN", "60")), busy=_busy)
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


_mesh_probe = {"ok": False, "ts": -1e9}
MESH_PAUSE_S = 300


def _mesh_url() -> str:
    port = os.environ.get("MIOS_PORTS_LLM_DISTRIBUTED") or (_toml_section("ports") or {}).get("llm_distributed")
    return f"http://127.0.0.1:{port}/v1" if port else ""


def _mesh_engine_failed() -> None:
    """A machine of it left in the middle of an answer. It may still listen while it waits for that machine, so
    nothing is asked of it for a while."""
    _mesh_probe.update(ok=False, ts=time.monotonic() + MESH_PAUSE_S)


async def _mesh_engine():
    """(url, model) of the llama.cpp engine that computes on all machines (RPC), while it serves here.
    Its own service proves the machines and the memory first; without them nothing listens."""
    model = ((_toml_section("llamacpp") or {}).get("distributed") or {}).get("model_name")
    url = _mesh_url()
    if not model or not url or _get_client is None:
        return None
    if time.monotonic() - _mesh_probe["ts"] > 10:
        try:
            reply = await (await _get_client()).get(f"{url}/models", timeout=1.0, headers=_inference_headers(url))
            _mesh_probe["ok"] = mios_lanes.serves_model(reply, model)
        except Exception:  # noqa: BLE001 -- not serving: this machine's own engine answers
            _mesh_probe["ok"] = False
        _mesh_probe["ts"] = time.monotonic()
    return (url, model) if _mesh_probe["ok"] else None


async def make_way(rows: list) -> list:
    """The (name, cfg) lanes of [nodes.*] that may work now: while the engine that computes on all machines (RPC) serves,
    the kinds in [llamacpp.distributed].give_way_lanes leave their processors and memory to it."""
    if not rows or not await _mesh_engine():
        return rows
    kinds = set(((_toml_section("llamacpp") or {}).get("distributed") or {}).get("give_way_lanes") or ())
    mesh = _mesh_url().rstrip("/")
    return [(name, cfg) for name, cfg in rows
            if cfg.get("lane") not in kinds or str(cfg.get("endpoint") or "").rstrip("/") == mesh]


async def _own_lanes() -> list:
    """The engines that speak for this machine, the best first: the one that computes on all machines,
    its own graphics card, its processor. Another machine's engine is never among them."""
    if _get_client is None or _is_remote_endpoint is None:
        return []
    found = [await _mesh_engine()]
    if not _is_remote_endpoint(_TOOL_BACKEND_HEAVY) and await _heavy_lane_up():
        found.append((_TOOL_BACKEND_HEAVY, _TOOL_BACKEND_HEAVY_MODEL))
    floor = (_cpu_node_base() if await _should_bypass_light_cpu_proxy(_TOOL_BACKEND, _TOOL_BACKEND_MODEL)
             else _TOOL_BACKEND)
    return [lane for lane in (*found, (floor, _TOOL_BACKEND_MODEL)) if lane]


async def _pick_tool_backend() -> tuple:
    """(url, model) for the client-tools loop -- delegated to the WS-1 unified lane
    resolver: the proven native heavy reasoner when reachable, else the always-on
    light lane. Both resolver and legacy fallback require fresh native engine
    evidence before a heavy request; model identity alone is insufficient."""
    if mios_native_sharing.primary_enabled():
        return await mios_native_sharing.selected(await _get_client())
    if (mesh := await _mesh_engine()) is not None:
        return mesh
    gpu_state = get_gpu_arbiter_state()
    if gpu_state != "AI_EXCLUSIVE" and not _peer_lanes():
        # Proactive Zero-Latency Gaming Failover: GPU is not in AI_EXCLUSIVE mode
        # (e.g. DRAINING_SLEEP, VM_ATTACHED). Immediately route to light (:8500)
        # or cpu_node (:8510) without any probe timeouts or errors!
        log.info("GPU arbiter in state %s: zero-latency routing to light/cpu lane (%s)", gpu_state, _TOOL_BACKEND)
        if await _should_bypass_light_cpu_proxy(_TOOL_BACKEND, _TOOL_BACKEND_MODEL):
            return _cpu_node_base(), _TOOL_BACKEND_MODEL
        return _TOOL_BACKEND, _TOOL_BACKEND_MODEL

    try:
        resolver = _lane_resolver()
        if not _primary_heavy_verified():
            resolver.mark_down(mios_lanes.HEAVY)  # cached health cannot outlive native proof
        lane = await resolver.pick("tool")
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


async def _leading_card():
    """The graphics card that would write the next answer, or None when a processor would."""
    try:
        url, model = await _pick_tool_backend()
    except Exception:  # noqa: BLE001 -- the caller has a lane of its own
        return None
    return None if url == _TOOL_BACKEND or is_cpu_node_endpoint(url) else (url, model)


async def _pick_tool_backend_alternative(attempted):
    """One ready alternative from native routing policy, never a literal node.

    The resolver's probe retains GPU-arbiter and served-model checks. Fresh
    readiness here is bounded to recovery after an actual inference failure.
    """
    distributed = (_toml_section("llamacpp") or {}).get("distributed", {})
    shared_attempted = any(model == distributed.get("model_name") for _, model in attempted)
    if mios_native_sharing.primary_enabled() or (mios_native_sharing.enabled() and shared_attempted):
        # One physical pool owns its workers. A failed lease never selects a second coordinator.
        return None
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
    distributed = (_toml_section("llamacpp") or {}).get("distributed", {})
    if mios_native_sharing.enabled() and model == distributed.get("model_name"):
        return await mios_native_sharing.selected(await _get_client())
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
    except mios_native_sharing.NativePoolUnavailable:
        raise
    except Exception as exc:
        log.warning("automatic inference selection failed; retaining configured floor: %s",
                    type(exc).__name__)
        return original

async def _pick_client_inference_backend(requested_model=None) -> tuple:
    """Resolve the public agent alias while preserving caller-selected model IDs."""
    from mios_config import BACKEND, BACKEND_MODEL, is_agent_alias
    explicit_model = bool(requested_model) and not is_agent_alias(requested_model, _toml_section)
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

