# AI-hint: A2A FEDERATION publish/server surface extracted VERBATIM from server.py (refactor R11 federation wave).
# AI-doc: usr/share/doc/mios/manual/federation.md

from __future__ import annotations

import asyncio
import collections
import hashlib
import json
import os
from mios_pipe.kernel.config import env_str
import uuid
import logging
from typing import Any, Optional

import httpx
from fastapi import APIRouter, Request
from fastapi.responses import JSONResponse, StreamingResponse

from mios_config import MCP_SERVER_PORT, PORT, _toml_section
import mios_callers
import mios_capreg
import mios_interop
import mios_public_web
import mios_crl
import mios_a2a_principal as _a2a_pp
from mios_pipe.federation import a2a_msg as _msg, payload_negotiation as _pn

log = logging.getLogger("mios-agent-pipe")

app = None
_AGENT_REGISTRY: dict = {}
_VERB_CATALOG: dict = {}
_SCRATCHPADS: dict = {}
_agent_lane = None
_agent_skill_tags = None
_match_user_cfg = None
_cap_skills = None
_get_client = None
_API_REQUIRE_AUTH = False
_client_env_var = None
_passport_load_priv = None
_passport_canonical_json = None
_passport_kid = None
_passport_sign = None
_passport_verify = None
PASSPORT_ALGO = None
PASSPORT_ENABLE = None
PASSPORT_AGENT_NAME = None
_A2A_PEERS: dict = {}
_A2A_PEER_SKILLS: dict = {}
_A2A_PEERS_LOCK = None
_A2A_REPUTATION = None
_a2a_send_message_to_peer = None
_passport_load_public = None
_check_inbound_principal = None
_reload_membership = None
_MCP_POOL = None

def configure(*, app=None, agent_registry=None, verb_catalog=None,
              scratchpads=None, agent_lane=None, agent_skill_tags=None,
              match_user_cfg=None, cap_skills=None, get_client=None,
              api_require_auth=None, client_env_var=None,
              passport_load_priv=None, passport_canonical_json=None,
              passport_kid=None, passport_sign=None, passport_verify=None,
              passport_algo=None, passport_enable=None,
              passport_agent_name=None, a2a_peers=None, a2a_peer_skills=None,
              a2a_peers_lock=None, a2a_reputation=None,
              a2a_send_message_to_peer=None, passport_load_public=None,
              check_inbound_principal=None, reload_membership=None,
              mcp_pool=None) -> None:
    """Inject server.py's runtime deps. Mutable registries/catalogs/scratchpad
    (incl. the consumer-side _A2A_PEERS/_A2A_PEER_SKILLS) are injected BY
    REFERENCE so server-side mutation stays visible to the builders + context
    projection + the @app /v1/a2a/* route logic. server.py may call configure()
    more than once (a partial set per call) as each dep becomes defined."""
    g = globals()
    if mcp_pool is not None:
        g["_MCP_POOL"] = mcp_pool
    if app is not None:
        g["app"] = app
    if agent_registry is not None:
        g["_AGENT_REGISTRY"] = agent_registry
    if verb_catalog is not None:
        g["_VERB_CATALOG"] = verb_catalog
    if scratchpads is not None:
        g["_SCRATCHPADS"] = scratchpads
    if agent_lane is not None:
        g["_agent_lane"] = agent_lane
    if agent_skill_tags is not None:
        g["_agent_skill_tags"] = agent_skill_tags
    if match_user_cfg is not None:
        g["_match_user_cfg"] = match_user_cfg
    if cap_skills is not None:
        g["_cap_skills"] = cap_skills
    if get_client is not None:
        g["_get_client"] = get_client
    if api_require_auth is not None:
        g["_API_REQUIRE_AUTH"] = api_require_auth
    if client_env_var is not None:
        g["_client_env_var"] = client_env_var
    if passport_load_priv is not None:
        g["_passport_load_priv"] = passport_load_priv
    if passport_canonical_json is not None:
        g["_passport_canonical_json"] = passport_canonical_json
    if passport_kid is not None:
        g["_passport_kid"] = passport_kid
    if passport_sign is not None:
        g["_passport_sign"] = passport_sign
    if passport_verify is not None:
        g["_passport_verify"] = passport_verify
    if passport_algo is not None:
        g["PASSPORT_ALGO"] = passport_algo
    if passport_enable is not None:
        g["PASSPORT_ENABLE"] = passport_enable
    if passport_agent_name is not None:
        g["PASSPORT_AGENT_NAME"] = passport_agent_name
    if a2a_peers is not None:
        g["_A2A_PEERS"] = a2a_peers
    if a2a_peer_skills is not None:
        g["_A2A_PEER_SKILLS"] = a2a_peer_skills
    if a2a_peers_lock is not None:
        g["_A2A_PEERS_LOCK"] = a2a_peers_lock
    if a2a_reputation is not None:
        g["_A2A_REPUTATION"] = a2a_reputation
    if a2a_send_message_to_peer is not None:
        g["_a2a_send_message_to_peer"] = a2a_send_message_to_peer
    if passport_load_public is not None:
        g["_passport_load_public"] = passport_load_public
    if check_inbound_principal is not None:
        g["_check_inbound_principal"] = check_inbound_principal
    if reload_membership is not None:
        g["_reload_membership"] = reload_membership

A2A_PROTOCOL_VERSION = str(
    env_str("MIOS_A2A_PROTOCOL_VERSION")
    or (_toml_section("a2a") or {}).get("protocol_version")
    or "1.0").strip()

def _a2a_cfg(key: str, default: Any = None) -> Any:
    """One [a2a] value: env MIOS_A2A_<KEY> overrides the layered mios.toml key."""
    env = env_str("MIOS_A2A_" + key.upper())
    if env.strip() != "":
        return env
    val = (_toml_section("a2a") or {}).get(key)
    return default if val is None else val

# Progressive payload negotiation ([a2a].payload_semantic_frame): when on, this
# node declares the semantic-frame extension on its AgentCard, accepts frame
# Parts inbound and replies in frames to a caller that asks for them. Off = the
# extension is not declared and a frame Part is not a text Part, so a peer falls
# back to plain text exactly as it does against any legacy endpoint.
A2A_PAYLOAD_SEMANTIC_FRAME = _pn._as_bool(
    _a2a_cfg("payload_semantic_frame", True), True)

def _reasoning_profile() -> dict:
    """This node's published reasoning profile from the [a2a].reasoning_* SSOT
    keys (effort, style, max output tokens, context window)."""
    return _pn.build_reasoning_profile({
        "effort": _a2a_cfg("reasoning_effort", ""),
        "style": _a2a_cfg("reasoning_style", ""),
        "max_output_tokens": _a2a_cfg("reasoning_max_output_tokens", 0),
        "context_window": _a2a_cfg("reasoning_context_window", 0),
        "model_tier": _a2a_cfg("reasoning_model_tier", "adaptive"),
        "cost_hint": _a2a_cfg("reasoning_cost_hint", 1.0),
        "capabilities": _a2a_cfg("reasoning_capabilities", []),
    })

from mios_pipe.federation.a2a_msg import (  # noqa: F401 -- re-exported
    _TS_SUBMITTED, _TS_WORKING, _TS_COMPLETED, _TS_FAILED, _TS_CANCELED,
    _TS_REJECTED, _ROLE_USER, _ROLE_AGENT, _A2A_ROLE_TO_V1, _A2A_TEXT_MEDIA_TYPE,
    _A2A_ERROR_DOMAIN, _A2A_ERRINFO_TYPE, _A2A_ERR_TASK_NOT_FOUND,
    _A2A_ERR_TASK_NOT_CANCELABLE, _A2A_ERR_UNSUPPORTED_OP,
    _A2A_REASON_TASK_NOT_FOUND, _A2A_REASON_TASK_NOT_CANCELABLE,
    _A2A_REASON_UNSUPPORTED_OP, _A2A_REASON_INVALID_ARGUMENT,
    _a2a_role_v1, _a2a_text_part, _a2a_reply_part, _a2a_now,
    _a2a_make_task, _a2a_rpc_ok, _a2a_rpc_err,
)

# The frame-aware message readers live in a2a_msg.py; these bind them to the
# live [a2a].payload_semantic_frame switch above (read at call time).
def _a2a_text_from_message(msg: dict) -> str:
    return _msg._a2a_text_from_message(msg, frames=A2A_PAYLOAD_SEMANTIC_FRAME)

def _a2a_request_frame(msg: Any) -> Optional[dict]:
    return _msg._a2a_request_frame(msg, frames=A2A_PAYLOAD_SEMANTIC_FRAME)

def _a2a_reply_format(params: Any) -> str:
    return _msg._a2a_reply_format(params, frames=A2A_PAYLOAD_SEMANTIC_FRAME)

from mios_pipe.federation import a2a_crl as _crl
from mios_pipe.federation import passport as _passport_doc
from mios_pipe.federation.passport import (  # noqa: F401 -- re-exported
    AGENT_PASSPORT_VERSION, AGNTCY_OASF_SCHEMA_VERSION)

from mios_pipe.federation.agentcard_sign import (
    _JWS_ALG_EDDSA,
    _A2A_CARD_SIG_FIELD,
    _b64u,
    _b64u_decode,
    _jcs_canonicalize,
    _agent_card_signing_input,
    _agent_card_signature as _agent_card_signature_raw,
    _verify_agent_card_signature as _verify_agent_card_signature_raw,
)

def _agent_card_signature(card: dict) -> "Optional[dict]":
    return _agent_card_signature_raw(
        card,
        load_priv_fn=_passport_load_priv,
        kid_fn=_passport_kid,
    )

def _verify_agent_card_signature(card: dict, *, public_key=None) -> "tuple[Optional[bool], str]":
    return _verify_agent_card_signature_raw(
        card,
        public_key=public_key,
        load_pub_fn=_passport_load_public,
        passport_agent_name=PASSPORT_AGENT_NAME,
    )

def _build_agent_card() -> dict:
    """Render the signed A2A v1.0 AgentCard (builder: federation/agentcard.py)."""
    from mios_pipe.federation.agentcard import build_agent_card
    _a2a_sec = (_toml_section("a2a") or {}).get("security") or {}
    schemes = (
        _a2a_sec.get("schemes")
        if isinstance(_a2a_sec, dict) and isinstance(_a2a_sec.get("schemes"), dict)
        else {"bearer": {"httpAuthSecurityScheme": {
            "scheme": "bearer",
            "description": "MiOS shared API key or a per-caller key "
                           "(Authorization: Bearer <token>)."}}})
    card = build_agent_card(
        base=f"http://localhost:{PORT}", protocol_version=A2A_PROTOCOL_VERSION,
        name=env_str("MIOS_A2A_AGENT_NAME", "MiOS AI"),
        description=app.description, version=app.version,
        provider_url=env_str(
            "MIOS_URLS_REPO", "https://github.com/mios-developer/MiOS.git"),
        registry=_AGENT_REGISTRY, agent_lane=_agent_lane,
        agent_skill_tags=_agent_skill_tags, verb_catalog_size=len(_VERB_CATALOG),
        security_schemes=schemes, require_auth=bool(_API_REQUIRE_AUTH),
        reasoning_profile=_reasoning_profile(),
        semantic_frame=bool(A2A_PAYLOAD_SEMANTIC_FRAME),
        identity_profile=_passport_doc.build_agent_identity_profile())
    _sig = _agent_card_signature(card)
    if _sig:
        card["signatures"] = [_sig]
    return card


_canonical_json = _jcs_canonicalize  # one RFC-8785 canonicaliser
def _build_agent_passport() -> dict:
    return _passport_doc.build_agent_passport(_canonical_json)

def _build_agntcy_manifest() -> dict:
    """Render the MiOS agent in OASF shape via the AiManifest model (SSOT: mios.toml [agntcy])."""
    card = _build_agent_card()
    from mios_pipe.lifecycle.manifest import build_ai_manifest
    return build_ai_manifest(
        card, _VERB_CATALOG, len(_AGENT_REGISTRY or {}),
        _toml_section("agntcy"),
        base=f"http://localhost:{PORT}", mcp_port=MCP_SERVER_PORT,
        a2a_version=A2A_PROTOCOL_VERSION).served()

async def a2a_skill_directory_logic() -> JSONResponse:
    """Logic for GET /a2a/skills (server.py keeps the thin @app route)."""
    try:
        try:
            _, _ucfg = _match_user_cfg()
        except Exception:  # noqa: BLE001
            _ucfg = {}
        ceiling = str((_ucfg or {}).get("max_permission") or "interactive")
        recipes = _toml_section("recipes") or {}
        skills = _cap_skills()
        man = mios_capreg.build_capability_manifest(
            _VERB_CATALOG, recipes, ceiling=ceiling, skills=skills)
        out = []
        for c in man:
            kind, nm = c.get("kind"), c.get("name")
            if kind == "verb":
                spec = _VERB_CATALOG.get(nm) or {}
            elif kind == "recipe":
                spec = recipes.get(nm) or {}
            else:
                spec = skills.get(nm) or {}
            out.append(mios_interop.to_a2a_skill(nm, spec, kind))
        if _MCP_POOL is not None:
            for t in _MCP_POOL.get_tools():
                out.append(mios_interop.to_a2a_skill(t["name"], t, "mcp"))
        return JSONResponse({"object": "mios.a2a.skill_directory",
                             "ceiling": ceiling, "count": len(out),
                             "skills": out})
    except Exception as e:  # noqa: BLE001 -- never 500 the surface
        return JSONResponse({"object": "mios.a2a.skill_directory",
                             "error": str(e), "skills": []})

def _a2a_messages_for(key: str) -> list:
    dq = _SCRATCHPADS.get(key)
    if not dq:
        return []
    msgs = []
    for e in dq:
        ts = e.get("ts", 0.0)
        agent = e.get("agent", "?")
        msgs.append({
            "role": _ROLE_AGENT,
            "messageId": f"msg_{int(ts * 1000)}_{agent}",
            "contextId": key,
            "taskId": agent,
            "parts": [_a2a_text_part(e.get("note", ""))],
            "metadata": {
                "agent": agent,
                "lane": e.get("lane", "") or "",
                "phase": e.get("phase", "") or "",
                "ts": ts,
            },
        })
    return msgs

def _a2a_context(ctx_id: str) -> dict:
    """A2A/ACP-shaped shared inter-agent context for a conversation: the
    contextId + the agent Message history other agents read for continuity."""
    return {
        "contextId": ctx_id,
        "protocolVersion": A2A_PROTOCOL_VERSION,
        "messages": _a2a_messages_for(ctx_id),
    }

def _principal_mode() -> str:
    raw = str(env_str(
        "MIOS_A2A_PRINCIPAL_MODE",
        str((_toml_section("agent_passport") or {}).get("principal_mode", "off")))
        ).strip().lower()
    if raw in {"require", "enforce", "1", "true", "yes"}:
        return "enforce"
    if raw == "verify":
        return "verify"
    return "off"

_A2A_PRINCIPAL_MODE = _principal_mode()
_A2A_PRINCIPAL_REQUIRE = _A2A_PRINCIPAL_MODE == "enforce"

def _a2a_principal_audit(outcome: str, reason: str, claims) -> None:
    """FED-G6 verify-tier audit: emit ONE structured (JSON) record for a principal
    check that verify-mode lets pass but enforce-mode would reject -- so an operator
    can watch what enforcing WOULD block before flipping the gate. Best-effort: an
    audit failure must never block the request it is only observing."""
    try:
        c = claims if isinstance(claims, dict) else {}
        log.warning("a2a-principal-audit %s", json.dumps(
            {"event": "a2a.principal.verify", "mode": "verify",
             "outcome": outcome, "reason": reason,
             "agent": c.get("agent"), "principal": c.get("principal")},
            sort_keys=True))
    except Exception:  # noqa: BLE001 -- audit must never block the request
        pass

def _a2a_principal_metadata(text: str, peer_id: str,
                           context_id: Optional[str],
                           routing_attestation: Optional[dict] = None) -> Optional[dict]:
    """{'claims':…, 'passport':envelope|None} to attach as message.metadata
    ['mios_principal'], or None when the passport system is disabled. Thin wrapper
    over mios_a2a_principal (pure logic) with the live principal + sign fn."""
    if not PASSPORT_ENABLE:
        return None
    env = _client_env_var.get()
    env = env if isinstance(env, dict) else {}
    principal = str(env.get("user_name") or env.get("user_email") or "").strip()
    return _a2a_pp.build_metadata(PASSPORT_AGENT_NAME, principal, peer_id,
                                  context_id, text, _passport_sign,
                                  routing_attestation)

_CRL_PATH = env_str("MIOS_CRL_PATH", "/var/lib/mios/agent-pipe/crl.json")
_CRL_CACHE: dict = {"mtime": -1.0, "crl": None}

def _load_crl() -> "mios_crl.CRL":
    return _crl.load_crl(_CRL_PATH, _CRL_CACHE)

def _crl_reload() -> "mios_crl.CRL":
    return _crl.crl_reload(_CRL_PATH, _CRL_CACHE)

def _crl_persist_revoke(ids) -> int:
    return _crl.crl_persist_revoke(_CRL_PATH, _CRL_CACHE, ids)

def _caller_key_revoked(token, entry=None) -> bool:
    return _crl.caller_key_revoked(_CRL_PATH, _CRL_CACHE, token, entry)

_crl_fingerprint = _crl.crl_fingerprint
_revoke_ids_from_body = _crl.revoke_ids_from_body

async def caller_key_revoke_logic(request) -> JSONResponse:
    _tok = (request.headers.get("authorization") or "").removeprefix("Bearer ").strip()
    who = _check_inbound_principal(_tok) if _check_inbound_principal else None
    if who is None:
        return JSONResponse(
            content={"error": {"message": "unauthorized",
                               "type": "invalid_request_error"}}, status_code=401)
    if who.get("scope") != "full":          # a narrow key must not lock others out
        return JSONResponse(
            content={"error": {"message": "revoking needs a key of scope full",
                               "type": "invalid_request_error"}}, status_code=403)
    try:
        body = await request.json()
    except Exception:  # noqa: BLE001
        return JSONResponse(content={"error": "invalid json"}, status_code=400)
    ids = _revoke_ids_from_body(body)
    if not ids:
        return JSONResponse(
            content={"error": "missing key identifier "
                              "(token|id|fingerprint|kid|principal)"}, status_code=400)
    try:
        added = _crl_persist_revoke(ids)
    except OSError as e:
        return JSONResponse(
            content={"error": f"CRL store not writable: {e}"}, status_code=500)
    return JSONResponse(content={"object": "mios.crl.revoke", "revoked": ids,
                                 "added": added, "crl_size": len(_load_crl())})

def _a2a_verify_principal(in_msg: dict) -> "tuple[Optional[bool], str, dict]":
    md = in_msg.get("metadata") if isinstance(in_msg, dict) else None
    verdict, reason, claims = _a2a_pp.verify(
        md, _a2a_text_from_message(in_msg), _passport_verify)
    if verdict and isinstance(claims, dict):
        try:
            crl = _load_crl()
            # The kid on file, not the envelope's: nothing signs that one.
            for _pid in (claims.get("principal"), claims.get("agent"),
                         _a2a_pp._passport_kid(str(claims.get("agent") or ""))):
                if _pid and crl.is_revoked(str(_pid)):
                    return (False, f"revoked principal: {_pid}", claims)
        except Exception:  # noqa: BLE001 -- degrade-open: a CRL bug never blocks
            pass
    return verdict, reason, claims

_A2A_TASKS: "collections.OrderedDict[str, dict]" = collections.OrderedDict()
_A2A_TASKS_LOCK = asyncio.Lock()
_A2A_TASKS_MAX = int(env_str("MIOS_A2A_TASKS_MAX", "512"))
_A2A_TERMINAL = {_TS_COMPLETED, _TS_FAILED, _TS_CANCELED, _TS_REJECTED}

async def _a2a_task_record(task: dict) -> None:
    """Insert/refresh a Task in the LRU store; evict oldest beyond cap."""
    tid = task.get("id")
    if not tid:
        return
    async with _A2A_TASKS_LOCK:
        _A2A_TASKS[tid] = task
        _A2A_TASKS.move_to_end(tid)
        while len(_A2A_TASKS) > _A2A_TASKS_MAX:
            _A2A_TASKS.popitem(last=False)

_A2A_PUSH_CONFIGS: dict = {}            # task_id -> {cfg_id: {url, token, …}}
_A2A_PUSH_LOCK = asyncio.Lock()

def _a2a_make_push_cfg_id() -> str:
    return uuid.uuid4().hex

def _redact_payload(val: Any) -> Any:
    try:
        from mios_pipe.redact import redact
        if isinstance(val, str):
            r, _ = redact(val)
            return r
        elif isinstance(val, dict):
            return {k: _redact_payload(v) for k, v in val.items()}
        elif isinstance(val, list):
            return [_redact_payload(v) for v in val]
    except Exception:
        pass
    return val

async def _a2a_fire_push_notifications(task: dict) -> None:
    """POST the Task envelope to every webhook registered for this task_id.
    Best-effort: each webhook POST runs in its own try/except so one bad
    consumer never blocks the others or the task itself. Called by
    _a2a_dispatch_send at every state transition."""
    tid = str(task.get("id") or "")
    if not tid:
        return
    async with _A2A_PUSH_LOCK:
        cfgs = list((_A2A_PUSH_CONFIGS.get(tid) or {}).values())
    if not cfgs:
        return

    task_redacted = _redact_payload(task)

    client = await _get_client()
    for cfg in cfgs:
        url = str(cfg.get("url") or "").strip()
        if not url:
            continue
        headers = {"Content-Type": "application/json"}
        tok = str(cfg.get("token") or "").strip()
        if tok:
            headers["Authorization"] = f"Bearer {tok}"
        try:
            if await asyncio.to_thread(mios_public_web.on_this_machine, url):
                raise PermissionError("another machine may not have this one post to its own local services")
            await client.post(url, json=task_redacted, headers=headers, timeout=10.0)
        except Exception as e:  # noqa: BLE001
            log.warning("a2a push notification to %s failed: %s", url, e)

async def _a2a_dispatch_send(task: dict,
                             reply_format: str = _pn.FORMAT_TEXT) -> dict:
    _in_msg = (task.get("history") or [{}])[0]
    text = _a2a_text_from_message(_in_msg)
    task["status"] = {"state": _TS_WORKING, "timestamp": _a2a_now()}
    await _a2a_task_record(task)
    await _a2a_fire_push_notifications(task)
    context_id = str(task.get("contextId") or "").strip()
    principal_ok, _, claims = _a2a_verify_principal(_in_msg)
    if context_id and principal_ok is True and isinstance(claims, dict):
        owner = "\0".join((str(claims.get("agent") or ""),
                            str(claims.get("principal") or "")))
        owner_key = hashlib.sha256(owner.encode("utf-8")).hexdigest()[:24]
        context_key = hashlib.sha256(context_id.encode("utf-8")).hexdigest()[:32]
        session_id = f"a2a:{owner_key}:{context_key}"
    else:
        # An unsigned or unverifiable caller may make a one-shot request, but
        # cannot collide with or resume another identity's persistent session.
        session_id = f"a2a:unverified:{task.get('id') or uuid.uuid4().hex}"
    body = {
        "model": env_str("MIOS_A2A_DEFAULT_MODEL", "MiOS AI"),
        "messages": [{"role": "user", "content": text}],
        "stream": False,
        "metadata": {"chat_id": session_id},
    }
    _budget = _pn.frame_max_tokens(
        _a2a_request_frame(_in_msg),
        _reasoning_profile().get("maxOutputTokens", 0))
    if _budget:
        body["max_tokens"] = _budget
    frame = _a2a_request_frame(_in_msg)
    requested_effort = ((frame or {}).get("o") or {}).get("effort")
    if requested_effort in _pn.REASONING_EFFORTS:
        body["reasoning_effort"] = requested_effort

    def _agent_msg(answer: str, ok: bool = True) -> dict:
        return {"role": _ROLE_AGENT, "messageId": str(uuid.uuid4()),
                "contextId": task.get("contextId") or "",
                "taskId": task.get("id") or "",
                "parts": [_a2a_reply_part(answer, reply_format, ok=ok)]}

    try:
        client = await _get_client()
        r = await client.post(
            f"http://127.0.0.1:{PORT}/v1/chat/completions",
            json=body, headers=mios_callers.passed_on(),
            timeout=httpx.Timeout(connect=5.0, read=600.0,
                                  write=10.0, pool=10.0),
        )
        if r.status_code != 200:
            task["status"] = {
                "state": _TS_FAILED, "timestamp": _a2a_now(),
                "message": _agent_msg(f"chat backend {r.status_code}", False)}
        else:
            data = r.json()
            answer = (((data.get("choices") or [{}])[0].get("message") or {})
                      .get("content") or "")
            task.setdefault("history", []).append(_agent_msg(answer))
            task.setdefault("artifacts", []).append({
                "artifactId": str(uuid.uuid4()),
                "name": "response",
                "parts": [_a2a_reply_part(answer, reply_format)],
            })
            task["status"] = {"state": _TS_COMPLETED, "timestamp": _a2a_now()}
    except Exception as e:  # noqa: BLE001 -- any failure -> task failed
        log.warning("a2a message/send failed: %s", e)
        task["status"] = {
            "state": _TS_FAILED, "timestamp": _a2a_now(),
            "message": _agent_msg(f"a2a dispatch error: {e}", False)}
    await _a2a_task_record(task)
    await _a2a_fire_push_notifications(task)
    return task

async def _a2a_jsonrpc_dispatch(msg: dict) -> dict:
    from mios_pipe.federation.a2a_rpc import jsonrpc_dispatch
    return await jsonrpc_dispatch(msg)

_A2A_STREAM_ENABLED = env_str("MIOS_A2A_STREAM", "1") != "0"

def _a2a_sse(mid, result=None, error=None) -> bytes:
    """One A2A JSON-RPC-over-SSE frame (data: <json>\\n\\n)."""
    payload = {"jsonrpc": "2.0", "id": mid}
    if error is not None:
        payload["error"] = error
    else:
        payload["result"] = result
    return ("data: " + json.dumps(payload) + "\n\n").encode("utf-8")

async def _a2a_stream_response(msg: dict) -> StreamingResponse:
    from mios_pipe.federation.a2a_rpc import principal_refusal
    mid = msg.get("id")
    params = msg.get("params") if isinstance(msg.get("params"), dict) else {}
    in_msg = params.get("message") if isinstance(params.get("message"), dict) else None

    async def _gen():
        try:
            if not in_msg or not _a2a_text_from_message(in_msg):
                yield _a2a_sse(mid, error={
                    "code": -32602, "message": "params.message has no text Parts",
                    "data": [{"@type": _A2A_ERRINFO_TYPE,
                              "reason": _A2A_REASON_INVALID_ARGUMENT,
                              "domain": _A2A_ERROR_DOMAIN}]})
                return
            refused = principal_refusal(in_msg)
            if refused:
                yield _a2a_sse(mid, error={"code": -32600, "message": refused})
                return
            task = _a2a_make_task(in_msg.get("contextId") or "", in_msg)
            await _a2a_task_record(task)
            _w = dict(task)
            _w["status"] = {"state": _TS_WORKING, "timestamp": _a2a_now()}
            yield _a2a_sse(mid, {"task": _w})           # StreamResponse: Task payload
            done = await _a2a_dispatch_send(task, _a2a_reply_format(params))
            yield _a2a_sse(mid, {"task": done})         # final Task frame (stream then closes)
        except Exception as e:  # noqa: BLE001 -- never crash the stream
            yield _a2a_sse(mid, error={"code": -32603, "message": str(e)[:160]})

    return StreamingResponse(_gen(), media_type="text/event-stream")

async def a2a_jsonrpc_logic(request) -> JSONResponse:
    """POST /a2a JSON-RPC 2.0 entry-point logic. Routes message/send, tasks/get,
    tasks/cancel, tasks/list (streaming + push tracked separately, returned as the
    spec UnsupportedOperation error). message/stream is intercepted to SSE before
    the dict/batch dispatch."""
    try:
        body = await request.json()
    except Exception:  # noqa: BLE001
        return JSONResponse(
            _a2a_rpc_err(None, -32700, "parse error"), status_code=400)
    if (_A2A_STREAM_ENABLED and isinstance(body, dict)
            and str(body.get("method") or "") == "message/stream"):
        return await _a2a_stream_response(body)
    if isinstance(body, list):           # JSON-RPC batch
        out: list = []
        for m in body:
            if isinstance(m, dict):
                out.append(await _a2a_jsonrpc_dispatch(m))
        return JSONResponse(out)
    if not isinstance(body, dict):
        return JSONResponse(
            _a2a_rpc_err(None, -32600, "invalid request"), status_code=400)
    return JSONResponse(await _a2a_jsonrpc_dispatch(body))

async def a2a_skills_list_logic() -> JSONResponse:
    """GET /v1/a2a/skills logic: the federated skill catalog -- every skill any
    ready peer declared, with the peer(s) that publish it. Reads the live
    consumer-side _A2A_PEER_SKILLS/_A2A_PEERS under the shared lock."""
    async with _A2A_PEERS_LOCK:
        skills = []
        for sid, peer_ids in _A2A_PEER_SKILLS.items():
            entries = []
            for pid in peer_ids:
                peer = _A2A_PEERS.get(pid) or {}
                match = next((s for s in (peer.get("skills") or [])
                              if s.get("id") == sid), None)
                entries.append({
                    "peer_id": pid,
                    "name": (match or {}).get("name"),
                    "description": (match or {}).get("description"),
                    "tags": (match or {}).get("tags") or [],
                })
            skills.append({"id": sid, "peers": entries})
    return JSONResponse({"object": "mios.a2a.skills", "skills": skills})


def _a2a_requested_effort(value: Any, text: str) -> str:
    requested = str(value or "").strip().lower()
    if requested in _pn.REASONING_EFFORTS:
        return requested
    words = len(str(text or "").split())
    if words <= 64:
        return "low"
    if words >= 320:
        return "high"
    return "medium"


def _a2a_identity_allows(peer: dict, *, required_scopes: list[str],
                         trust_domain: str, data_classification: str,
                         data_region: str) -> bool:
    if not (required_scopes or trust_domain or data_classification or data_region):
        return True
    identity = peer.get("identity_profile") or {}
    if not identity:
        return False
    if required_scopes and not set(required_scopes).issubset(
            set(identity.get("capability_scopes") or [])):
        return False
    if trust_domain and identity.get("trust_domain") != trust_domain:
        return False
    handling = identity.get("data_handling") or {}
    if (data_classification
            and handling.get("classification") != data_classification):
        return False
    if (data_region
            and data_region.lower() not in {str(v).lower()
                                            for v in handling.get("regions", [])}):
        return False
    return True


def _a2a_rank_peer_ids(peer_ids: list[str], *, effort: str,
                       required_scopes: list[str], trust_domain: str,
                       data_classification: str, data_region: str) -> list[str]:
    """Rank only by caller-measured outcomes first. Signed card metadata may
    break ties by effort/tier/cost; peer-supplied quality scores are ignored."""
    effort_order = {name: i for i, name in enumerate(_pn.REASONING_EFFORTS)}
    target_tier = "heavy" if effort == "high" else (
        "light" if effort in {"minimal", "low"} else "standard")
    original = {pid: i for i, pid in enumerate(peer_ids)}
    ranked = []
    for pid in peer_ids:
        peer = _A2A_PEERS.get(pid) or {}
        profile = peer.get("reasoning_profile") or {}
        if not _a2a_identity_allows(
                peer, required_scopes=required_scopes,
                trust_domain=trust_domain,
                data_classification=data_classification,
                data_region=data_region):
            continue
        measured = 0.5
        observations = 0
        if _A2A_REPUTATION is not None:
            try:
                measured = float(_A2A_REPUTATION.score(pid))
                row = (_A2A_REPUTATION.snapshot().get(pid) or {})
                observations = int(row.get("ok", 0)) + int(row.get("bad", 0))
            except (AttributeError, TypeError, ValueError):
                measured, observations = 0.5, 0
        profile_effort = str(profile.get("effort") or "").lower()
        effort_fit = (effort_order.get(profile_effort, -1)
                      >= effort_order.get(effort, 0))
        tier = str(profile.get("modelTier") or "").lower()
        tier_fit = tier in {target_tier, "adaptive"}
        try:
            cost = float(profile.get("costHint"))
        except (TypeError, ValueError):
            cost = float("inf")
        ranked.append(((-measured, -observations, not effort_fit,
                        not tier_fit, cost, original[pid]), pid))
    return [pid for _, pid in sorted(ranked)]

async def a2a_dispatch_logic(request) -> JSONResponse:
    """POST /v1/a2a/dispatch logic: forward a message to a chosen A2A peer.
    Body: {peer_id?, skill?, text|message, contextId?}. If peer_id missing but
    skill given, picks the most reliable ready peer that advertises that skill.
    Returns the spec Task envelope."""
    try:
        body = await request.json()
    except Exception:  # noqa: BLE001
        return JSONResponse({"error": "invalid json"}, status_code=400)
    peer_id = str(body.get("peer_id") or "").strip() or None
    skill = str(body.get("skill") or "").strip() or None
    context_id = str(body.get("contextId")
                     or body.get("context_id") or "").strip() or None
    required_scopes = body.get("required_scopes") or []
    required_scopes = ([str(v).strip() for v in required_scopes
                        if isinstance(v, str) and v.strip()]
                       if isinstance(required_scopes, list) else [])
    trust_domain = str(body.get("trust_domain") or "").strip()
    data_classification = str(body.get("data_classification") or "").strip()
    data_region = str(body.get("data_region") or "").strip()
    text = body.get("text")
    if not text and isinstance(body.get("message"), dict):
        parts = (body["message"].get("parts") or [])
        text = "".join(str(p.get("text") or "") for p in parts
                       if isinstance(p, dict))
    text = str(text or "").strip()
    if not text:
        return JSONResponse({"error": "missing 'text' or 'message'"},
                            status_code=400)
    effort = _a2a_requested_effort(body.get("reasoning_effort"), text)
    if not peer_id and skill:
        async with _A2A_PEERS_LOCK:
            candidates = list(_A2A_PEER_SKILLS.get(skill) or [])
            ready = [pid for pid in candidates
                     if (_A2A_PEERS.get(pid) or {}).get("status") == "ready"]
        ranked = _a2a_rank_peer_ids(
            ready, effort=effort, required_scopes=required_scopes,
            trust_domain=trust_domain,
            data_classification=data_classification, data_region=data_region)
        if ranked:
            peer_id = ranked[0]
    if not peer_id:
        return JSONResponse(
            {"error": "no peer matched (provide peer_id or skill)"},
            status_code=404)
    if required_scopes or trust_domain or data_classification or data_region:
        selected = _A2A_PEERS.get(peer_id) or {}
        if not _a2a_identity_allows(
                selected, required_scopes=required_scopes,
                trust_domain=trust_domain,
                data_classification=data_classification,
                data_region=data_region):
            return JSONResponse(
                {"error": "peer identity does not satisfy the requested trust policy"},
                status_code=403)
    return JSONResponse(await _a2a_send_message_to_peer(
        peer_id, text, context_id=context_id, reasoning_effort=effort))

async def passport_verify_logic(request) -> JSONResponse:
    """POST /passport/verify logic: structured (ok, reason) verdict over a posted
    passport envelope (optionally op-hash-bound to a (table, fields) payload),
    without holding the signer's private key."""
    try:
        body = await request.json()
    except (json.JSONDecodeError, ValueError):
        return JSONResponse(
            content={"error": "invalid JSON body"}, status_code=400)
    envelope = body.get("envelope")
    if not isinstance(envelope, dict):
        return JSONResponse(
            content={"error": "envelope object required"},
            status_code=400)
    payload_for_hash = None
    table = body.get("table")
    fields = body.get("fields")
    if table and isinstance(fields, dict):
        payload_for_hash = (str(table), fields)
    ok, reason = _passport_verify(envelope, payload_for_hash)
    return JSONResponse(content={
        "ok": ok,
        "reason": reason,
        "agent": envelope.get("agent"),
        "kid": envelope.get("kid"),
        "alg": envelope.get("alg"),
    })

async def passport_public_key_logic(agent: str = "") -> JSONResponse:
    """GET /passport/public-key logic: return the requested agent's public PEM
    (defaults to this service's own identity). Lets external integrators bootstrap
    verification without filesystem access."""
    target = (agent or PASSPORT_AGENT_NAME).strip()
    pub = _passport_load_public(target)
    if pub is None:
        return JSONResponse(
            content={"error": f"no public key for {target}"},
            status_code=404)
    from cryptography.hazmat.primitives import serialization
    pem = pub.public_bytes(
        encoding=serialization.Encoding.PEM,
        format=serialization.PublicFormat.SubjectPublicKeyInfo,
    ).decode()
    return JSONResponse(content={
        "agent": target,
        "alg": PASSPORT_ALGO,
        "public_key_pem": pem,
    })

a2a_router = APIRouter()

@a2a_router.get("/a2a/skills")
async def a2a_skill_directory(request: Request) -> JSONResponse:
    return await a2a_skill_directory_logic()

@a2a_router.get("/a2a/contexts/{context_id}")
async def a2a_context_get(context_id: str) -> JSONResponse:
    return JSONResponse(_a2a_context(context_id))

@a2a_router.get("/v1/contexts/{context_id}")
async def a2a_context_get_v1(context_id: str) -> JSONResponse:
    """/v1 convenience alias for the A2A shared context."""
    return JSONResponse(_a2a_context(context_id))

@a2a_router.post("/a2a")
async def a2a_jsonrpc(request: Request) -> JSONResponse:
    """A2A JSON-RPC 2.0 entry point. Routes message/send, tasks/get,
    tasks/cancel, tasks/list (streaming + push tracked separately as P2.2 /
    P3.3, returned as the spec UnsupportedOperation error). LOCAL-ONLY by
    binding, matching the rest of the A2A surface; tailnet exposure deferred
    until an auth gate ships. Routes to a2a_jsonrpc_logic (same module)."""
    return await a2a_jsonrpc_logic(request)

@a2a_router.post("/a2a/jsonrpc")
async def a2a_jsonrpc_alias(request: Request) -> JSONResponse:
    """Explicit alias for clients that expect the conventional /a2a/jsonrpc
    path. Delegates to the same dispatcher."""
    return await a2a_jsonrpc(request)

@a2a_router.post("/a2a/peers/reload")
async def a2a_peers_reload(request: Request) -> JSONResponse:
    """FED-G3: explicit hot-reload of agent/node/peer membership. Always credential-
    gated (a control-plane mutation), independent of the global api_require_auth flag."""
    _tok = (request.headers.get("authorization") or "").removeprefix("Bearer ").strip()
    if _check_inbound_principal(_tok) is None:
        return JSONResponse(
            content={"error": {"message": "unauthorized", "type": "invalid_request_error"}},
            status_code=401)
    out = await _reload_membership(reason="api")
    return JSONResponse(content={"object": "mios.membership.reload", **out})

@a2a_router.post("/v1/admin/keys/revoke")
async def caller_key_revoke(request: Request) -> JSONResponse:
    """FED-G8: revoke a caller key -- append its id to the CRL + hot-reload so the
    credential is refused immediately, no restart. ADMIN: credential-gated like
    peers/reload, independent of the global api_require_auth flag. Calls
    caller_key_revoke_logic (same module)."""
    return await caller_key_revoke_logic(request)

@a2a_router.get("/.well-known/agent-card.json")
async def a2a_agent_card() -> JSONResponse:
    """A2A AgentCard at the spec well-known path."""
    return JSONResponse(_build_agent_card())

@a2a_router.get("/.well-known/agent.json")
async def a2a_agent_card_legacy() -> JSONResponse:
    """Legacy A2A well-known path (pre-0.3 clients)."""
    return JSONResponse(_build_agent_card())

@a2a_router.get("/.well-known/agent-passport.json")
async def agent_passport() -> JSONResponse:
    """Open Agent Passport: verifiable issuer-signed agent IDENTITY +
    AUTHORITY at the spec well-known path. Native standard; complements the A2A
    AgentCard (capabilities) at /.well-known/agent-card.json."""
    return JSONResponse(_build_agent_passport())

@a2a_router.get("/.well-known/agntcy-manifest.json")
async def agntcy_manifest_wellknown() -> JSONResponse:
    """AGNTCY OASF manifest at the conventional well-known path so a
    discovery directory can scrape this MiOS instance the same way A2A
    clients scrape the agent card."""
    return JSONResponse(_build_agntcy_manifest())

@a2a_router.get("/v1/a2a/peers")
async def a2a_peers_list() -> JSONResponse:
    """Inspect the consumer-side A2A client. Every external peer's status +
    skills_count + protocolVersion + agent_name -- the proof the registry
    was read and cards were fetched. Reads the same live consumer-side peer
    registry + reputation configure() injects for the dispatch/skills logic."""
    async with _A2A_PEERS_LOCK:
        peers = []
        for v in _A2A_PEERS.values():
            peers.append({
                "id": v.get("id"),
                "url": v.get("url"),
                "label": v.get("label"),
                "status": v.get("status"),
                "protocolVersion": v.get("protocolVersion"),
                "agent_name": v.get("agent_name"),
                "skills_count": len(v.get("skills") or []),
                "card_signature": v.get("card_signature"),
                "payload_format": v.get("payload_format") or _pn.FORMAT_TEXT,
                "payload_fallback": v.get("payload_fallback"),
                "reasoning_profile": v.get("reasoning_profile"),
                "error": v.get("error"),
            })
    return JSONResponse({"object": "mios.a2a.peers", "peers": peers,
                         "reputation": _A2A_REPUTATION.snapshot()})  # #54

@a2a_router.get("/v1/a2a/skills")
async def a2a_skills_list() -> JSONResponse:
    """Federated skill catalog: every skill any ready peer declared, with the
    peer(s) that publish it. Routing layer for capability-based dispatch. Calls
    a2a_skills_list_logic (same module)."""
    return await a2a_skills_list_logic()

@a2a_router.post("/v1/a2a/dispatch")
async def a2a_dispatch(request: Request) -> JSONResponse:
    """Forward a message to a chosen A2A peer.
    Body: {peer_id?, skill?, text|message, contextId?}.
    If peer_id missing but skill given, picks the first ready peer that
    advertises that skill. Returns the spec Task envelope. Calls
    a2a_dispatch_logic (same module)."""
    return await a2a_dispatch_logic(request)

@a2a_router.post("/passport/verify")
async def passport_verify(request: Request) -> JSONResponse:
    """Cross-agent verification: any agent POSTs {envelope, payload?} and gets a
    structured (ok, reason) response without holding the signer's private key.
    Calls passport_verify_logic (same module)."""
    return await passport_verify_logic(request)

@a2a_router.get("/passport/public-key")
async def passport_public_key(agent: str = "") -> JSONResponse:
    """Return the requested agent's public PEM. Defaults to this
    service's own agent identity. Lets external integrators
    bootstrap verification without filesystem access. Calls
    passport_public_key_logic (same module)."""
    return await passport_public_key_logic(agent)

@a2a_router.get("/v1/agent-card")
async def a2a_agent_card_alias() -> JSONResponse:
    """Convenience alias under /v1 for clients that don't probe
    the well-known path."""
    return JSONResponse(_build_agent_card())

@a2a_router.get("/v1/agntcy/manifest")
async def agntcy_manifest_v1() -> JSONResponse:
    """/v1 alias for the AGNTCY OASF manifest."""
    return JSONResponse(_build_agntcy_manifest())
