# AI-hint: KV-cache paging, slot locking, forking, and round-robin slicing extracted from agent_call.py.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/agent_call.py
from __future__ import annotations
from typing import Optional
import asyncio
import contextlib
import json
import os
import time
from . import agent_call as _p

def _kv_base(ep: str) -> str:
    """The llama-server root (strip a trailing /v1) where /slots lives."""
    return ep[:-3].rstrip("/") if (ep or "").endswith("/v1") else (ep or "").rstrip("/")

def _kv_filename(conv: str) -> str:
    """A filesystem-safe slot-save filename for one conversation's KV. The file
    lands under the server's --slot-save-path on the llama.cpp host. WS-A4:
    delegates to mios_kvfork.kv_filename so the naming has ONE source (the fork
    child-filename derivation and this paging filename can never diverge)."""
    return _p._kvfork_kv_filename(conv)

def _kv_lock(key: str) -> "asyncio.Lock":
    lk = _p._KV_LOCKS.get(key)
    if lk is None:
        lk = asyncio.Lock()
        _p._KV_LOCKS[key] = lk
    return lk

_SAVED_CONVS: set = set()
_LLM_LIGHT_YAML_CACHE: dict = {}
_ENDPOINT_SLOTS_CACHE: dict = {}

def _stable_hash(s: str) -> int:
    import hashlib
    return int(hashlib.md5(s.encode("utf-8")).hexdigest(), 16)

def _get_llm_light_config() -> dict:
    global _LLM_LIGHT_YAML_CACHE
    if _LLM_LIGHT_YAML_CACHE:
        return _LLM_LIGHT_YAML_CACHE
    yaml_path = _p.env_str("MIOS_LLM_LIGHT_YAML", "/usr/share/mios/llamacpp/mios-llm-light.yaml")
    if not os.path.exists(yaml_path):
        return {}
    try:
        import yaml
        with open(yaml_path, "r", encoding="utf-8") as f:
            data = yaml.safe_load(f)
            if isinstance(data, dict):
                _LLM_LIGHT_YAML_CACHE = data
                return data
    except Exception as e:
        _p.log.warning("Failed to parse mios-llm-light.yaml: %s", e)
    return {}

def _is_gemma_or_qwen(model: str) -> bool:
    if not model:
        return False
    model_lower = model.lower()
    if "gemma" in model_lower or "qwen" in model_lower:
        return True
    try:
        cfg = _get_llm_light_config()
        models = cfg.get("models", {})
        for key, entry in models.items():
            aliases = [a.lower() for a in entry.get("aliases", [])]
            if key.lower() == model_lower or model_lower in aliases:
                if "gemma" in key.lower() or "qwen" in key.lower():
                    return True
                cmd = str(entry.get("cmd", "")).lower()
                if "gemma" in cmd or "qwen" in cmd:
                    return True
    except Exception as e:
        _p.log.debug("Error in _is_gemma_or_qwen: %s", e)
    return False

async def _get_slot_count(client, ep: str, model: Optional[str] = None) -> int:
    base = _kv_base(ep)
    cache_key = f"{base}#{model or ''}"
    if cache_key in _ENDPOINT_SLOTS_CACHE:
        return _ENDPOINT_SLOTS_CACHE[cache_key]
    urls = []
    if model:
        urls.append(f"{base}/upstream/{model}/slots")
    urls.append(f"{base}/slots")
    for url in urls:
        try:
            r = await client.get(url, timeout=_p.KV_PAGING_TIMEOUT)
            if r.status_code == 200:
                data = r.json()
                if isinstance(data, list):
                    n = len(data)
                    if n > 0:
                        _ENDPOINT_SLOTS_CACHE[cache_key] = n
                        return n
        except Exception as e:
            _p.log.debug("Failed to get slots count from %s: %s", url, e)
    return 1

async def _kv_slot_action(client, ep: str, action: str, conv: str,
                          model: "Optional[str]" = None,
                          slot_id: Optional[int] = None) -> bool:
    """POST one llama.cpp slot save|restore for conversation `conv`. Best-effort:
    returns False (never raises) on any failure.

    Passes swa_full=true / --swa-full=true for Gemma/Qwen family models on restore."""
    sid = slot_id if slot_id is not None else _p.KV_PAGING_SLOT
    base = _kv_base(ep)
    urls = []
    if model:
        urls.append(f"{base}/upstream/{model}/slots/{sid}")
    urls.append(f"{base}/slots/{sid}")

    is_swa = (action == "restore" and _is_gemma_or_qwen(model))

    params = {"action": action}
    if is_swa:
        params["swa_full"] = "true"
        params["--swa-full"] = "true"

    body = {"filename": _kv_filename(conv)}
    if is_swa:
        body["swa_full"] = True
        body["--swa-full"] = True

    for url in urls:
        try:
            r = await client.post(
                url,
                params=params,
                content=json.dumps(body).encode("utf-8"),
                headers={"Content-Type": "application/json"},
                timeout=_p.KV_PAGING_TIMEOUT)
            if r.status_code == 200:
                return True
            _p.log.debug("kv %s %s conv=%s -> %s", action, url, conv, r.status_code)
        except Exception as e:  # noqa: BLE001 -- paging is best-effort
            _p.log.debug("kv %s %s failed: %s", action, url, e)
    return False

@contextlib.asynccontextmanager
async def _kv_paging(client, ep: str, cfg: dict, engine):
    if not (_p.KV_PAGING_ENABLE and ep and _p._endpoint_is_llamacpp(ep, cfg, engine)):
        yield
        return
    conv = _p._conv_key_var.get()
    if not conv:
        yield
        return
    model = (cfg or {}).get("model")

    n_slots = await _get_slot_count(client, ep, model)
    slot_id = _stable_hash(conv) % n_slots
    key = f"{_kv_base(ep)}#{slot_id}"

    async with _kv_lock(key):
        resident = _p._KV_RESIDENT.get(key)
        if resident != conv:
            if resident is not None:                       # page OUT (unload)
                await _kv_slot_action(client, ep, "save", resident, model, slot_id)
                _SAVED_CONVS.add(resident)
                _p._KV_RESIDENT[key] = None

            has_snapshot = (conv in _SAVED_CONVS)
            if not has_snapshot and _p.KV_SLOTS_DIR:
                import os
                has_snapshot = os.path.exists(os.path.join(_p.KV_SLOTS_DIR, _kv_filename(conv)))

            if has_snapshot:
                await _kv_slot_action(client, ep, "restore", conv, model, slot_id)  # page IN
            _p._KV_RESIDENT[key] = conv
        try:
            yield
        except BaseException:
            # Cancellation/error already unwinds and closes the owned response.
            # Optional disk snapshots must not extend a caller/reviewer deadline;
            # keep admission held until that response cleanup finishes.
            raise
        else:
            await _kv_slot_action(client, ep, "save", conv, model, slot_id)
            _SAVED_CONVS.add(conv)

async def _kv_fork(client, ep: str, cfg: dict, engine, src_conv: str,
                  dst_conv: str) -> dict:
    if not (_p.KV_FORK_ENABLE and _p.KV_PAGING_ENABLE and ep
            and _p._endpoint_is_llamacpp(ep, cfg, engine)):
        return {"forked": False, "reason": "kv_fork disabled or endpoint not llama.cpp"}
    ok, reason = _p._kvfork_validate(src_conv, dst_conv)
    if not ok:
        return {"forked": False, "reason": reason}

    model = (cfg or {}).get("model")
    n_slots = await _get_slot_count(client, ep, model)
    slot_id = _stable_hash(dst_conv) % n_slots
    key = f"{_kv_base(ep)}#{slot_id}"

    async with _kv_lock(key):
        resident = _p._KV_RESIDENT.get(key)
        if resident is not None and resident != dst_conv:
            await _kv_slot_action(client, ep, "save", resident, model, slot_id)
            _SAVED_CONVS.add(resident)
            _p._KV_RESIDENT[key] = None

        restore_ok = False
        save_ok = False
        for action, conv, _fname in _p._kvfork_plan(src_conv, dst_conv):
            res = await _kv_slot_action(client, ep, action, conv, model, slot_id)
            if action == "restore":
                restore_ok = res
            else:
                save_ok = res
        forked, reason = _p._kvfork_outcome(restore_ok, save_ok)
        if forked:
            _p._KV_RESIDENT[key] = dst_conv  # the slot now holds the child's KV
            _SAVED_CONVS.add(dst_conv)
    return {"forked": forked, "reason": reason}

def _rr_eligible(body: dict, ep: str, cfg: dict, engine) -> bool:
    """A fan-out dispatch is RR-preemptible only when preemption can both HELP and
    be done safely: RR is on, the priority gate is active (it is what re-orders
    waiters), the lane is a llama.cpp /slots lane (save/restore actually work),
    and this is a PLAIN completion -- no tools[] -> no multi-step tool loop to
    bisect mid-flight (that needs the WS-A11 Context seam)."""
    return bool(_p.RR_ENABLE and _p.PRIORITY_QUEUE_ENABLE
                and not (body or {}).get("tools")
                and (body or {}).get("messages")
                and ep and _p._endpoint_is_llamacpp(ep, cfg, engine))

async def _rr_slice(client, ep: str, model, messages, max_tokens, headers, slot_id: Optional[int] = None):
    """One bounded completion slice on a llama.cpp /v1 lane. cache_prompt + a
    pinned id_slot reuse the warm (or just-restored) KV so only the new suffix is
    decoded. Returns (text, finished); `finished` is True on a real stop/EOS
    (finish_reason not in {length, ''}) -- else the slice hit the token budget and
    more remains."""
    sid = slot_id if slot_id is not None else _p.KV_PAGING_SLOT
    payload = {"model": model, "messages": messages,
               "max_tokens": int(max_tokens), "stream": False,
               "cache_prompt": True, "id_slot": sid,
               "chat_template_kwargs": {"enable_thinking": False}}
    hdrs = {"Content-Type": "application/json", **(headers or {})}
    if _p._BACKEND_KEY and ep.split("://")[-1].split("/")[0] in _p._AUTH_HOSTPORTS:
        for _k in [k for k in hdrs if k.lower() == "authorization"]:
            hdrs.pop(_k)
        hdrs["Authorization"] = f"Bearer {_p._BACKEND_KEY}"
    r = await client.post(ep.rstrip("/") + "/chat/completions",
                           content=json.dumps(payload).encode("utf-8"),
                           headers=hdrs, timeout=_p.RR_SLICE_TIMEOUT)
    r.raise_for_status()
    j = r.json()
    ch = (j.get("choices") or [{}])[0]
    text = str((ch.get("message") or {}).get("content") or "")
    finished = (ch.get("finish_reason") or "") not in ("length", "")
    return text, finished

async def _rr_run(client, ep: str, model, messages, *, conv: str,
                  priority: float, max_tokens, headers=None,
                  lane_key: str = "", est_vram: int = 0,
                  cfg: Optional[dict] = None) -> str:
    """Interruptible chunked decode (WS-A12). Enforces unified lock order
    _GLOBAL_PRIORITY_GATE -> endpoint semaphore -> lane semaphore.
    Across preemption, releases lane + endpoint semaphores before yielding the
    priority gate, ensuring no dispatch holds an endpoint permit while waiting
    on the gate (task_3483). Returns the full assistant text. Degrade-open: ANY failure
    falls back to one completion of the whole budget; the partial is never lost."""
    held = False
    partial, produced = "", 0
    total = int(max_tokens or _p.RR_SLICE_TOKENS)

    @contextlib.asynccontextmanager
    async def _ep_lane_scope():
        sem = _p._endpoint_sem(ep) if _p._endpoint_sem else contextlib.nullcontext()
        lkey = lane_key or (_p._lane_sem_key(cfg) if (_p._lane_sem_key and cfg) else "")
        lsem = _p._lane_sem(lkey) if (_p._lane_sem and lkey) else contextlib.nullcontext()
        async with sem:
            async with lsem:
                if _p._model_active and est_vram:
                    try:
                        await _p._model_active(ep, model, 1, est_vram)
                    except Exception:
                        pass
                try:
                    yield
                finally:
                    if _p._model_active and est_vram:
                        try:
                            await _p._model_active(ep, model, -1, est_vram)
                        except Exception:
                            pass

    try:
        n_slots = await _get_slot_count(client, ep, model)
        slot_id = _stable_hash(conv) % n_slots
        if _p._GLOBAL_PRIORITY_GATE is not None:
            await _p._GLOBAL_PRIORITY_GATE.acquire(priority)
            held = True
        q = _p.mios_preempt.Quantum(time.monotonic(), _p.RR_QUANTUM_S)
        while produced < total:
            preempted = False
            async with _ep_lane_scope():
                msgs = list(messages)
                if partial:                       # continue the assistant turn
                    msgs.append({"role": "assistant", "content": partial})
                want = min(_p.RR_SLICE_TOKENS, total - produced)
                text, finished = await _rr_slice(client, ep, model, msgs, want, headers, slot_id)
                partial += text
                produced += want
                if finished or not text:
                    break
                try:
                    head = _p._GLOBAL_PRIORITY_GATE.head_priority() if _p._GLOBAL_PRIORITY_GATE else None
                except Exception:  # noqa: BLE001
                    head = None
                action = _p.mios_preempt.decide(
                    finished=False,
                    quantum_expired=q.expired(time.monotonic()),
                    higher_priority_waiting=(head is not None and head > priority),
                    can_suspend=_p._PREEMPT.can_admit() if _p._PREEMPT else False)
                if action != _p.mios_preempt.PREEMPT:
                    continue
                slot = _p._PREEMPT.acquire_slot() if _p._PREEMPT else None
                if slot is None:                  # lost the slot race -> keep running
                    continue
                await _kv_slot_action(client, ep, "save", conv, model, slot_id)
                _p._PREEMPT.suspend(_p.mios_preempt.Snapshot(conv, priority, produced, partial, slot))
                preempted = True

            if preempted:
                if held and _p._GLOBAL_PRIORITY_GATE is not None:
                    _p._GLOBAL_PRIORITY_GATE.release()
                    held = False
                try:
                    if _p._GLOBAL_PRIORITY_GATE is not None:
                        await _p._GLOBAL_PRIORITY_GATE.acquire(priority)  # blocks till we're next
                        held = True
                finally:
                    if _p._PREEMPT:
                        _p._PREEMPT.discharge(conv)      # free our snapshot slot
                async with _ep_lane_scope():
                    await _kv_slot_action(client, ep, "restore", conv, model, slot_id)
                q = _p.mios_preempt.Quantum(time.monotonic(), _p.RR_QUANTUM_S)  # fresh quantum
        return partial
    except asyncio.CancelledError:
        raise
    except Exception:  # noqa: BLE001 -- degrade-open: one shot for the whole budget
        _p.log.warning("RR preemptible decode failed; single-completion fallback",
                    exc_info=True)
        if _p._PREEMPT and _p._PREEMPT.is_suspended(conv):
            _p._PREEMPT.discharge(conv)
        if not held and _p._GLOBAL_PRIORITY_GATE is not None:
            try:
                await _p._GLOBAL_PRIORITY_GATE.acquire(priority)
                held = True
            except Exception:  # noqa: BLE001
                pass
        try:
            async with _ep_lane_scope():
                n_slots = await _get_slot_count(client, ep, model)
                slot_id = _stable_hash(conv) % n_slots
                text, _ = await _rr_slice(client, ep, model, list(messages), total, headers, slot_id)
                return (partial + text) if partial else text
        except Exception:  # noqa: BLE001
            return partial
    finally:
        if held and _p._GLOBAL_PRIORITY_GATE is not None:
            try:
                _p._GLOBAL_PRIORITY_GATE.release()
            except Exception:  # noqa: BLE001
                pass

def _host_threshold_val(key: str, default: _p.Any) -> _p.Any:
    try:
        ai = _p._toml_section("ai")
        thresholds = ai.get("host_thresholds") or {}
        return thresholds.get(key, default)
    except Exception:
        return default

def _get_gpu_vram_usage() -> float:
    import subprocess
    try:
        p = subprocess.run(
            ["nvidia-smi", "--query-gpu=memory.used,memory.total", "--format=csv,nounits,noheader"],
            capture_output=True, text=True, timeout=3
        )
        if p.returncode == 0 and p.stdout:
            parts = p.stdout.strip().split(",")
            if len(parts) == 2:
                used = float(parts[0].strip())
                total = float(parts[1].strip())
                return (used / total) * 100.0
    except Exception:
        pass
    return 0.0

def _get_cpu_load() -> float:
    try:
        import psutil
        return float(psutil.cpu_percent())
    except Exception:
        pass
    return 0.0

def _get_budget_ceil(key: str, default: int) -> int:
    try:
        budget = _p._toml_section("budget")
        return int(budget.get(key, default))
    except Exception:
        return default
