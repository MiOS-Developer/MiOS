# AI-hint: Offline stdlib unit tests for mios_dispatch (verb-to-bash dispatch chokepoint).
# AI-related: usr/lib/mios/agent-pipe/mios_dispatch.py
# AI-doc: usr/share/doc/mios/manual/agent-pipe.md
"""Stdlib assert-script gates for mios_dispatch -- run: python test_mios_dispatch.py"""
import shlex
import asyncio
import contextvars
import time

import mios_dispatch

_CATALOG = {
    "web_search": {"cmd": "mios-web-search -n {limit=5} {query!}"},
    "open_url": {"cmd": "mios-open-url {url!}"},
    "knowledge_search": {"cmd": "mios-knowledge {query!}"},
    "launch_app": {"cmd": "mios-launch {name!}", "cmd_args": "mios-launch {name!}{args*}"},
}

_conv = contextvars.ContextVar("conv", default="conv-1")
_prop = contextvars.ContextVar("prop", default=None)
_rec = contextvars.ContextVar("rec", default=None)
_agent = contextvars.ContextVar("agent", default="")

def _base_configure():
    mios_dispatch.configure(
        verb_catalog=_CATALOG,
        high_privilege_verbs=frozenset({"open_url"}),
        launch_verbs=frozenset({"launch_app", "open_url"}),
        web_dispatch_jitter_s=0.0,
        dispatch_dedup=False,
        native_loop_date_in_query=False,
        launcher_sock="/nonexistent/launcher.sock",
        dispatch_inflight={},
        conv_key_var=_conv,
        recency_ctx_var=_rec,
        proposal_var=_prop,
        dispatch_agent_var=_agent,
        resolve_verb_key=lambda n: n,
        current_date_str=lambda: time.strftime("%Y-%m-%d"),
        emit_dispatch_dedup_event=lambda *a, **k: None,
        db_fire=lambda coro: None,
        db_post=lambda *a, **k: None,
        db_create=lambda *a, **k: {},
    )

_base_configure()
cmd = mios_dispatch._build_dispatch_cmd("pc_key", {"key": "Ctrl+S"})
assert cmd == "mios-pc-control key-combo Ctrl+S", repr(cmd)
cmd = mios_dispatch._build_dispatch_cmd("pc_key", {"key": "Enter"})  # single key
assert cmd == "mios-pc-control key Enter", repr(cmd)
cmd = mios_dispatch._build_dispatch_cmd("pc_click", {"x": 10, "y": 20, "button": "left"})
assert cmd == "mios-pc-control click 10 20 left", repr(cmd)

cmd = mios_dispatch._build_dispatch_cmd("web_search", {"query": "hello world", "limit": 3})
assert cmd == "mios-web-search -n 3 'hello world'", repr(cmd)
assert mios_dispatch._build_dispatch_cmd("open_url", {"url": ""}) is None
cmd = mios_dispatch._build_dispatch_cmd("open_url", {"url": "https://x.test"})
assert cmd == "mios-open-url https://x.test", repr(cmd)

_planner_sample = ["web_search", "open_url", "knowledge_search", "pc_key", "pc_click"]
for v in _planner_sample:
    args = {"query": "q", "url": "https://x.test", "key": "a", "x": 1, "y": 2}
    out = mios_dispatch._build_dispatch_cmd(v, args)
    assert out, f"dispatch table missing planner verb {v!r}: {out!r}"
assert mios_dispatch._build_dispatch_cmd("totally_unknown_verb", {}) is None

_SYN_CATALOG = {
    "zqx_verb": {
        "params": {
            "mode_qq": {"enum": ["aa1", "bb2", "cc3"]},
            "free_kk": {},  # no enum -> never enum-validated
        },
    },
}
_SYN_MAP = {"zqx_verb": {"mode_qq": ["mq_alias"]}}
mios_dispatch.configure(
    verb_catalog=_SYN_CATALOG,
    verb_arg_synonyms=_SYN_MAP,
    sandbox_enforce=False,
    sandbox_self_confined=("xx-selfwrap",),
)

assert mios_dispatch._arg_with_synonyms("zqx_verb", "mode_qq", {"mode_qq": "aa1"}) == "aa1"
assert mios_dispatch._arg_with_synonyms("zqx_verb", "mode_qq", {"mq_alias": "bb2"}) == "bb2"
assert mios_dispatch._arg_with_synonyms("zqx_verb", "mode_qq", {"nope": "x"}) == ""

assert mios_dispatch._validate_enum_args("zqx_verb", {"mode_qq": "bb2"}) is None
_err = mios_dispatch._validate_enum_args("zqx_verb", {"mode_qq": "zzz9"})
assert _err and "not allowed" in _err, repr(_err)
assert mios_dispatch._validate_enum_args("zqx_verb", {"free_kk": "whatever"}) is None
assert mios_dispatch._validate_enum_args("unknown_verb_xx", {"a": "b"}) is None

_prof = mios_dispatch._dispatch_sandbox_profile("zqx_verb")
assert hasattr(_prof, "confined") and callable(getattr(_prof, "to_dict", None)), _prof
_c, _ws = mios_dispatch._sandbox_wrap_cmd("zqx_verb", "echo zz", _prof)
assert _c == "echo zz" and _ws is None, (_c, _ws)

_SELF_CATALOG = {"wrapme_vv": {"permission": "write", "sandbox_profile": "workspace"}}
mios_dispatch.configure(verb_catalog=_SELF_CATALOG, sandbox_enforce=True,
                        sandbox_self_confined=("xx-selfwrap",))
_prof_c = mios_dispatch._dispatch_sandbox_profile("wrapme_vv")
assert _prof_c.confined is True, _prof_c.to_dict()
_c3, _ws3 = mios_dispatch._sandbox_wrap_cmd("wrapme_vv", "xx-selfwrap echo hi", _prof_c)
assert _c3 == "xx-selfwrap echo hi" and _ws3 is None, (_c3, _ws3)
_c4, _ws4 = mios_dispatch._sandbox_wrap_cmd("wrapme_vv", "echo hi", _prof_c)
assert _c4 != "echo hi" and "mios-sandbox-exec" in _c4 and _ws4 is not None, (_c4, _ws4)

_broker_called = {"n": 0}

async def _explode_bounded(*a, **k):
    _broker_called["n"] += 1
    raise AssertionError("broker/_dispatch_bounded reached on a gated verb!")

def test_hitl_gate():
    _base_configure()
    mios_dispatch._dispatch_bounded = _explode_bounded
    mios_dispatch._hitl_block_reason = lambda tool, args: "human approval required"
    mios_dispatch._HITL_ARBITER_URL = ""
    mios_dispatch._pending_hash = lambda tool, args: "deadbeef"
    mios_dispatch._hitl_record_pending = lambda *a, **k: None
    res = asyncio.run(mios_dispatch.dispatch_mios_verb("open_url", {"url": "https://x.test"},
                                                       session_id="s1"))
    assert res.get("hitl_blocked") is True, res
    assert res.get("exit_code") == 126, res
    assert res.get("success") is False, res
    assert _broker_called["n"] == 0, "broker must NOT be reached on a HITL-gated verb"

test_hitl_gate()

def test_firewall_gate():
    _base_configure()
    mios_dispatch._dispatch_pdp_reason = lambda tool: None
    mios_dispatch._dispatch_quota_reason = lambda tool: None
    mios_dispatch._validate_enum_args = lambda t, a: None

    async def _tainted(session_id):
        return True, "open_url->external"
    mios_dispatch._session_is_tainted = _tainted
    res = asyncio.run(mios_dispatch._dispatch_mios_verb_inner(
        "open_url", {"url": "https://x.test"}, session_id="s1"))
    assert res.get("tainted") is True, res
    assert res.get("success") is False, res
    assert "firewall_block" in (res.get("stderr") or ""), res

test_firewall_gate()

async def _aret_none(*a, **k):
    return None

def test_hitl_inner_chokepoint_no_bypass():
    _base_configure()
    mios_dispatch._dispatch_pdp_reason = lambda tool: None
    mios_dispatch._dispatch_quota_reason = lambda tool: None
    mios_dispatch._validate_enum_args = lambda t, a: None
    mios_dispatch._HITL_ARBITER_URL = ""
    mios_dispatch._hitl_gate = _aret_none

    mios_dispatch._hitl_block_reason = lambda tool, args: None
    res_off = asyncio.run(mios_dispatch._dispatch_mios_verb_inner(
        "zzz_synth_verb", {"a": 1}, session_id="s1"))
    assert not res_off.get("hitl_blocked"), res_off

    mios_dispatch._hitl_block_reason = lambda tool, args: "human approval required"
    res_on = asyncio.run(mios_dispatch._dispatch_mios_verb_inner(
        "zzz_synth_verb", {"a": 1}, session_id="s1"))
    assert res_on.get("hitl_blocked") is True, res_on
    assert res_on.get("exit_code") == 126 and res_on.get("success") is False, res_on
    print("[PASS] inner chokepoint enforces the [ai] HITL gate (no silent bypass)")

test_hitl_inner_chokepoint_no_bypass()

class _Request:
    """The parts of a starlette Request the /v1/dispatch route reads."""

    def __init__(self, headers=None, caller=None):
        self.headers = {k.lower(): v for k, v in (headers or {}).items()}
        self.scope = {} if caller is None else {"mios_caller": caller}


def test_dispatch_persists_taint_row():
    _base_configure()
    captured = {}

    def _cap_create(table, row=None, **kw):
        captured["table"] = table
        captured["row"] = row
        return "INSERT_SQL;"          # representative SQL the splice appends to

    def _cap_post(sql):
        captured["posted"] = sql
        return ("POSTED", sql)

    def _cap_fire(x):
        captured["fired"] = x

    mios_dispatch.configure(db_create=_cap_create, db_post=_cap_post, db_fire=_cap_fire)

    async def _fake_dispatch(tool, args, *, session_id=None):
        return {"success": True, "tool": "open_url",
                "args": {"url": "https://x.test"},
                "output": "fetched external page", "latency_ms": 7,
                "tainted": True, "taint_reason": "external_open_url:https://x.test"}

    orig_dispatch = mios_dispatch.dispatch_mios_verb
    try:
        mios_dispatch.dispatch_mios_verb = _fake_dispatch

        body = {"tool": "open_url", "args": {"url": "https://x.test"}, "session_id": "s9"}
        asyncio.run(mios_dispatch.dispatch_verb(body, _Request()))

        assert captured.get("table") == "tool_call", captured
        row = captured.get("row") or {}
        assert row.get("tainted") is True, row
        assert row.get("taint_reason") == "external_open_url:https://x.test", row
        assert row.get("tool") == "open_url", row
        assert captured.get("fired") is not None, "row write must fire"
        assert "session = s9" in str(captured.get("posted") or ""), captured
        assert row.get("session_id") == "s9", "PostgreSQL's mirror of the row must carry the session"

        import mios_firewall

        async def _fake_read(sql, pg_sql=None, pg_params=None):
            if row.get("tainted"):
                return [{"result": [{"ts": "t", "tool": row["tool"],
                                     "taint_reason": row["taint_reason"]}]}]
            return [{"result": []}]

        mios_firewall._db_read = _fake_read
        tainted, chain = asyncio.run(mios_firewall._session_is_tainted("s9"))
        assert tainted is True and "open_url" in chain, (tainted, chain)

        def _boom_post(sql):
            raise RuntimeError("db down")
        mios_dispatch.configure(db_post=_boom_post)
        out = asyncio.run(mios_dispatch.dispatch_verb(body, _Request()))
        assert out is not None, "dispatch must still return when the audit write fails"
        print("[PASS] /v1/dispatch persists a tainting tool_call row (A9/F2)")
    finally:
        mios_dispatch.dispatch_mios_verb = orig_dispatch

test_dispatch_persists_taint_row()


def test_dispatch_route_names_the_person_a_front_end_acts_for():
    """Open WebUI's tools: a call from a front end ([security.local_callers].front_ends) must name its
    signed-in person; that person is what the permission checks see, and the chat's conversation is
    the approval key and the taint session -- as in the chat. Nothing reaches a launcher socket here."""
    import json as _json
    import os as _os
    import sys as _sys
    _sys.path.insert(0, _os.path.abspath(_os.path.join(_os.path.dirname(__file__), "..")))
    import mios_callers

    _base_configure()
    env_var = contextvars.ContextVar("client_env", default=None)
    conv_var = contextvars.ContextVar("conv", default="default")

    def _fake_client_env(body, headers):
        vars_ = (body or {}).get("variables") or {}
        return {"user_name": vars_.get("user_name", ""), "user_email": vars_.get("user_email", ""),
                "location": ""}

    mios_dispatch.configure(client_env=_fake_client_env, client_env_var=env_var, conv_key_var=conv_var)
    seen = []

    async def _fake_dispatch(tool, args, *, session_id=None):
        seen.append({"tool": tool, "args": args, "session_id": session_id,
                     "person": env_var.get(), "conversation": conv_var.get()})
        return {"success": True, "tool": tool, "args": args, "output": "ok", "latency_ms": 1}

    front_ends = {817}
    orig = (mios_dispatch.dispatch_mios_verb, mios_callers.acts_for_people)
    try:
        mios_dispatch.dispatch_mios_verb = _fake_dispatch
        mios_callers.acts_for_people = lambda uid: uid in front_ends
        body = {"tool": "open_app", "args": {"name": "spotify"}, "conversation": "openwebui:chat-1"}

        async def _route(body, request):
            return await mios_dispatch.dispatch_verb(dict(body), request)

        # 1. A front end that names nobody is refused, plainly, and nothing runs.
        resp = asyncio.run(_route(body, _Request(caller=817)))
        out = _json.loads(resp.body)
        assert resp.status_code == 403 and out["success"] is False, (resp.status_code, out)
        assert "did not say who is signed in" in out["stderr"], out
        assert seen == [], seen

        # 2. The same call naming its person runs for that person, in that chat's approval scope and taint session.
        headers = {"X-OpenWebUI-User-Id": "u1", "X-OpenWebUI-User-Name": "Pat%20Example",
                   "X-OpenWebUI-User-Email": "pat@example.test", "X-OpenWebUI-Chat-Id": "chat-1"}
        resp = asyncio.run(_route(body, _Request(headers, caller=817)))
        assert resp.status_code == 200, resp.status_code
        assert seen[-1]["person"]["user_name"] == "Pat Example", seen
        assert seen[-1]["person"]["user_email"] == "pat@example.test", seen
        assert seen[-1]["conversation"] == "openwebui:chat-1", seen
        assert seen[-1]["session_id"] == "openwebui:chat-1", seen
        assert seen[-1]["args"] == {"name": "spotify"}, seen

        # 3. An account that is no front end (agent-pipe's own MCP server) is unchanged.
        resp = asyncio.run(_route({"tool": "open_app", "args": {"name": "x"}}, _Request(caller=850)))
        assert resp.status_code == 200 and seen[-1]["person"] is None and seen[-1]["session_id"] is None, seen

        # 4. A conversation key or session id with other characters is refused (it becomes a session id).
        resp = asyncio.run(_route({**body, "conversation": "openwebui:x; DROP"}, _Request(headers, caller=817)))
        assert resp.status_code == 400, resp.status_code
        resp = asyncio.run(_route({**body, "session_id": "s9; DROP"}, _Request(headers, caller=817)))
        assert resp.status_code == 400, resp.status_code

        # 5. A page that taints, fetched through the chat's tool, taints that chat: the row carries its session.
        rows = []
        mios_dispatch.configure(db_create=lambda table, row=None, **kw: rows.append((table, dict(row))) or "SQL;",
                                db_post=lambda sql: sql, db_fire=lambda x: None)

        async def _tainting(tool, args, *, session_id=None):
            return {"success": True, "tool": tool, "args": args, "output": "page", "latency_ms": 1,
                    "tainted": True, "taint_reason": "fetch_page_external"}
        mios_dispatch.dispatch_mios_verb = _tainting
        asyncio.run(_route({"tool": "fetch_page", "args": {"url": "https://x.test"},
                            "conversation": "openwebui:chat-1"}, _Request(headers, caller=817)))
        assert rows and rows[-1][0] == "tool_call" and rows[-1][1].get("session_id") == "openwebui:chat-1", rows
        print("[PASS] /v1/dispatch: a front end names its signed-in person; the chat is the approval and taint scope")
    finally:
        mios_dispatch.dispatch_mios_verb, mios_callers.acts_for_people = orig
        mios_dispatch.configure(conv_key_var=_conv)
        mios_dispatch._client_env = mios_dispatch._client_env_var = None


test_dispatch_route_names_the_person_a_front_end_acts_for()

def test_sandbox_profile_coverage():
    import os
    import mios_sandbox
    try:
        import tomllib
    except ImportError:  # py<3.11
        import tomli as tomllib
    _here = os.path.dirname(os.path.abspath(__file__))
    _cands = [os.environ.get("MIOS_TOML"),
              "/usr/share/mios/mios.toml",
              os.path.join(_here, "..", "..", "..", "share", "mios", "mios.toml")]
    _path = next((p for p in _cands if p and os.path.exists(p)), None)
    assert _path, f"mios.toml not found (tried {_cands})"
    with open(_path, "rb") as _f:
        verbs = (tomllib.load(_f).get("verbs") or {})
    assert verbs, "no [verbs.*] catalog in mios.toml"

    tagged = {}
    for name, v in verbs.items():
        if not isinstance(v, dict):
            continue
        prof = v.get("sandbox_profile")
        perm = str(v.get("permission", "read")).lower()
        if prof is None:
            continue
        tagged[name] = (prof, perm)
        assert mios_sandbox.resolve_profile(perm, explicit=prof).confined, \
            f"{name}: sandbox_profile={prof!r} did not resolve to a confined profile"
        assert perm != "read", \
            f"{name}: read-only verb must not declare sandbox_profile"

    assert tagged, "A6 regression: ZERO verbs declare sandbox_profile (dead bwrap)"
    _must_confine = [n for n in ("run_code", "coderun", "code_mode",
                                 "text_create", "text_str_replace", "text_insert",
                                 "file_edit", "powershell_run") if n in verbs]
    _missing = [n for n in _must_confine if n not in tagged]
    assert not _missing, f"A6: code/file-mutation verbs missing sandbox_profile: {_missing}"
    print(f"[PASS] A6 sandbox_profile coverage: {len(tagged)} verbs opt in, "
          "all resolve confined + non-read")

test_sandbox_profile_coverage()

def test_agent_access_control():
    _test_catalog = {
        "container_restart": {"cmd": "echo restarting", "tier": "destructive"},
        "safe_verb": {"cmd": "echo safe", "tier": "routine"},
    }
    _test_agents = {
        "routine_agent": {"privilege_group": "routine"},
        "privileged_agent": {"privilege_group": "privileged"},
    }

    orig_hitl_block_reason = mios_dispatch._hitl_block_reason
    orig_pdp = mios_dispatch._dispatch_pdp_reason
    orig_quota = mios_dispatch._dispatch_quota_reason
    orig_enum = mios_dispatch._validate_enum_args
    orig_gate = mios_dispatch._hitl_gate
    orig_arbiter = mios_dispatch._HITL_ARBITER_URL
    orig_bounded = mios_dispatch._dispatch_bounded

    mios_dispatch._hitl_block_reason = lambda tool, args: None
    mios_dispatch._dispatch_pdp_reason = lambda tool: None
    mios_dispatch._dispatch_quota_reason = lambda tool: None
    mios_dispatch._validate_enum_args = lambda t, a: None
    async def _mock_void(*a, **k): return None
    mios_dispatch._hitl_gate = _mock_void
    mios_dispatch._HITL_ARBITER_URL = ""
    async def _mock_bounded(tool, args, *, session_id=None):
        return {"success": True, "output": f"ok-{tool}"}
    mios_dispatch._dispatch_bounded = _mock_bounded

    mios_dispatch.configure(
        verb_catalog=_test_catalog,
        agent_registry=_test_agents,
        db_fire=lambda *a, **k: None,
        db_post=lambda *a, **k: None,
        db_create=lambda *a, **k: {},
    )

    try:
        ctx1 = contextvars.copy_context()
        def _run_routine():
            _agent.set("routine_agent")
            res = asyncio.run(mios_dispatch.dispatch_mios_verb("container_restart", {}))
            assert res.get("hitl_blocked") is True, f"routine_agent calling destructive verb should be HITL blocked: {res}"

            res2 = asyncio.run(mios_dispatch.dispatch_mios_verb("safe_verb", {}))
            assert res2.get("hitl_blocked") is not True, f"routine_agent calling safe verb should NOT be blocked: {res2}"
            assert res2.get("output") == "ok-safe_verb", res2

        ctx1.run(_run_routine)

        ctx2 = contextvars.copy_context()
        def _run_privileged():
            _agent.set("privileged_agent")
            res = asyncio.run(mios_dispatch.dispatch_mios_verb("container_restart", {}))
            assert res.get("hitl_blocked") is not True, f"privileged_agent calling destructive verb should not be HITL blocked: {res}"
            assert res.get("output") == "ok-container_restart", res

        ctx2.run(_run_privileged)
    finally:
        mios_dispatch._hitl_block_reason = orig_hitl_block_reason
        mios_dispatch._dispatch_pdp_reason = orig_pdp
        mios_dispatch._dispatch_quota_reason = orig_quota
        mios_dispatch._validate_enum_args = orig_enum
        mios_dispatch._hitl_gate = orig_gate
        mios_dispatch._HITL_ARBITER_URL = orig_arbiter
        mios_dispatch._dispatch_bounded = orig_bounded
        _base_configure()

    print("[PASS] agent access control: routine blocked on destructive, privileged allowed")

test_agent_access_control()

def test_normalize_container_exec():
    s1 = "docker exec -it my-container bash"
    r1 = mios_dispatch.normalize_container_exec(s1)
    assert "podman" in r1, r1
    assert "docker" not in r1, r1

    s2 = "podman exec -it code-server bash"
    r2 = mios_dispatch.normalize_container_exec(s2)
    assert "mios-agents" in r2, r2
    assert "code-server" not in r2, r2

    s3 = "podman exec -it mios-agents bash"
    r3 = mios_dispatch.normalize_container_exec(s3)
    assert "-it" not in r3, r3
    assert "-t" not in r3, r3
    assert "-i" in r3, r3  # -i should be kept!

    s3_long = "podman exec --tty mios-agents bash"
    r3_long = mios_dispatch.normalize_container_exec(s3_long)
    assert "--tty" not in r3_long, r3_long

    s4 = "podman exec -i mios-agents bash"
    r4 = mios_dispatch.normalize_container_exec(s4)
    assert r4.endswith("true"), r4

    s4_path = "podman exec -i mios-agents /bin/bash"
    r4_path = mios_dispatch.normalize_container_exec(s4_path)
    assert r4_path.endswith("true"), r4_path

    s_multi = "docker exec -it code-server bash\nWrite-Output 'hello'"
    r_multi = mios_dispatch.normalize_container_exec(s_multi)
    assert "podman exec -i mios-agents true" in r_multi, r_multi
    assert "Write-Output 'hello'" in r_multi, r_multi

    print("[PASS] container exec normalization tests")

test_normalize_container_exec()

# ---------------------------------------------------------------------------
# Rule-of-Two and CaMeL quarantine: the two SECURITY gates at the dispatch
# chokepoint. Both had ZERO coverage. Each is exercised through configure()
# with a stubbed taint oracle -- no DB, no network, no live verb.
# ---------------------------------------------------------------------------

_RO2_CATALOG = {
    # tainted + sensitive + state-change = the all-three posture RO2 blocks on.
    "danger": {"cmd": "x", "permission": "write", "sensitive": True},
    # sensitive but read-only: <=2 axes, so RO2 proceeds while quarantine bites.
    "peek":   {"cmd": "x", "permission": "read", "sensitive": True},
    "benign": {"cmd": "x", "permission": "read"},
}

def _wire_gates(*, ro2="off", quarantine="off", tainted=True, approved=None):
    """Configure just enough for the two gates, and stub the taint oracle."""
    hitl_var = contextvars.ContextVar("hitl_approved", default=None)
    if approved is not None:
        hitl_var.set(approved)
    mios_dispatch.configure(
        verb_catalog=_RO2_CATALOG,
        rule_of_two_mode=ro2,
        quarantine_mode=quarantine,
        hitl_approved_var=hitl_var,
    )
    import mios_firewall
    mios_firewall._CHAT_UNTRUSTED.clear()

    async def _stub_tainted(session_id):
        return tainted, ["stub-chain"]

    mios_dispatch._session_is_tainted = _stub_tainted
    mios_dispatch._hitl_record_pending = lambda *a, **k: None
    return hitl_var

def test_rule_of_two_gate():
    # off -> never consulted, whatever the posture.
    _wire_gates(ro2="off", tainted=True)
    assert asyncio.run(mios_dispatch._rule_of_two_gate(
        "danger", {}, session_id="s1")) is None

    # audit -> observes, never blocks.
    _wire_gates(ro2="audit", tainted=True)
    assert asyncio.run(mios_dispatch._rule_of_two_gate(
        "danger", {}, session_id="s1")) is None

    # enforce + all three axes -> BLOCK.
    _wire_gates(ro2="enforce", tainted=True)
    blocked = asyncio.run(mios_dispatch._rule_of_two_gate(
        "danger", {}, session_id="s1"))
    assert blocked and blocked.get("rule_of_two_blocked") is True, blocked

    # enforce, but untainted -> only two axes -> proceed.
    _wire_gates(ro2="enforce", tainted=False)
    assert asyncio.run(mios_dispatch._rule_of_two_gate(
        "danger", {}, session_id="s1")) is None

    # enforce + tainted, but the verb is neither sensitive nor state-changing.
    _wire_gates(ro2="enforce", tainted=True)
    assert asyncio.run(mios_dispatch._rule_of_two_gate(
        "benign", {}, session_id="s1")) is None

    # Neither a session nor a conversation -> A cannot be established -> proceed.
    _wire_gates(ro2="enforce", tainted=True)
    mios_dispatch._conv_key_var = contextvars.ContextVar("conv", default="")
    assert asyncio.run(mios_dispatch._rule_of_two_gate("danger", {})) is None

    print("[PASS] rule-of-two gate: off/audit/enforce, all-three vs fewer")

def test_rule_of_two_same_turn_approval_downgrades():
    """The human who approved THIS exact action may run it -- keyed on the
    action hash, so an approval for a DIFFERENT action must not carry over."""
    args = {"path": "/tmp/x"}
    _wire_gates(ro2="enforce", tainted=True)
    right = mios_dispatch._pending_hash("danger", args)

    _wire_gates(ro2="enforce", tainted=True, approved=right)
    assert asyncio.run(mios_dispatch._rule_of_two_gate(
        "danger", args, session_id="s1")) is None, "matching approval must downgrade"

    _wire_gates(ro2="enforce", tainted=True, approved="not-the-right-hash")
    blocked = asyncio.run(mios_dispatch._rule_of_two_gate(
        "danger", args, session_id="s1"))
    assert blocked, "an approval for a different action must NOT downgrade"
    print("[PASS] rule-of-two: approval is action-hash keyed")

def test_quarantine_gate():
    # off -> never consulted.
    _wire_gates(quarantine="off", tainted=True)
    assert asyncio.run(mios_dispatch._quarantine_gate(
        "danger", {}, session_id="s1")) is None

    # audit -> observes, never blocks.
    _wire_gates(quarantine="audit", tainted=True)
    assert asyncio.run(mios_dispatch._quarantine_gate(
        "danger", {}, session_id="s1")) is None

    # enforce + tainted + privileged -> BITE.
    _wire_gates(quarantine="enforce", tainted=True)
    assert asyncio.run(mios_dispatch._quarantine_gate(
        "danger", {}, session_id="s1")) is not None

    # STRICTER SUPERSET of rule-of-two: a tainted read-only SENSITIVE verb is
    # only two axes, so RO2 proceeds -- quarantine still bites.
    _wire_gates(ro2="enforce", quarantine="enforce", tainted=True)
    assert asyncio.run(mios_dispatch._rule_of_two_gate(
        "peek", {}, session_id="s1")) is None, "RO2 needs all three"
    assert asyncio.run(mios_dispatch._quarantine_gate(
        "peek", {}, session_id="s1")) is not None, "quarantine bites on the superset"

    # untainted -> nothing to quarantine.
    _wire_gates(quarantine="enforce", tainted=False)
    assert asyncio.run(mios_dispatch._quarantine_gate(
        "danger", {}, session_id="s1")) is None

    print("[PASS] quarantine gate: bites on the strict superset of rule-of-two")

def test_gates_degrade_open():
    """ANY internal error must fall back to the EXISTING gates, never crash and
    never newly block everything -- a gate that fails closed here would take the
    whole dispatch plane down."""
    for gate in (mios_dispatch._rule_of_two_gate, mios_dispatch._quarantine_gate):
        _wire_gates(ro2="enforce", quarantine="enforce", tainted=True)

        async def _boom(session_id):
            raise RuntimeError("taint oracle exploded")

        mios_dispatch._session_is_tainted = _boom
        assert asyncio.run(gate("danger", {}, session_id="s1")) is None, \
            f"{gate.__name__} must degrade OPEN on an internal error"
    print("[PASS] both gates degrade open on an internal error")

test_rule_of_two_gate()
test_rule_of_two_same_turn_approval_downgrades()
test_quarantine_gate()
test_gates_degrade_open()

print("test_mios_dispatch: ALL PASS")


# ==============================================================================
# Consolidated from test_mios_dispatch_cmd.py (task_1006)
# ==============================================================================
# AI-hint: Isolation tests for mios_pipe.routing.dispatch_cmd -- the verb->bash command BUILDER extracted from the dispatch chokepoint (task_251).
# AI-doc: usr/share/doc/mios/manual/agent-pipe.md

import sys

from mios_pipe.routing import dispatch_cmd as C

_fails_dispatch_cmd = 0

def _check_dispatch_cmd(name, cond, detail=""):
    global _fails_dispatch_cmd
    if cond:
        print(f"ok   - {name}")
    else:
        _fails_dispatch_cmd += 1
        print(f"FAIL - {name}" + (f" -- {detail}" if detail else ""))

_CATALOG = {
    "web_search":  {"cmd": "mios-web-search -n {limit=5} {query!}", "permission": "read"},
    "open_url":    {"cmd": "mios-open-url {url!}", "permission": "write"},
    # Opts IN to confinement via an explicit profile -- the only shape that may
    # ever be sandbox-wrapped.
    "confined":    {"cmd": "mios-run {x!}", "permission": "write",
                    "sandbox_profile": "strict"},
    "selfconfined": {"cmd": "already-confined {x!}", "permission": "write",
                     "sandbox_profile": "strict"},
    # A write verb WITHOUT the explicit opt-in: tier alone must not wrap it.
    "unconfined":  {"cmd": "mios-run {x!}", "permission": "write"},
}

def _wire(*, enforce=False):
    C.configure(verb_catalog=_CATALOG, sandbox_enforce=enforce,
                sandbox_self_confined=("already-confined",))

def t_standalone_configuration():
    """The module is driven by configure() alone -- no mios_dispatch, no server."""
    _wire()
    _check_dispatch_cmd("configure: catalog is injected", "web_search" in C._VERB_CATALOG)
    _check_dispatch_cmd("configure: enforce flag is injected", C.SANDBOX_ENFORCE is False)
    _wire(enforce=True)
    _check_dispatch_cmd("configure: enforce flag updates", C.SANDBOX_ENFORCE is True)

def t_build_dispatch_cmd():
    _wire()
    cmd = C._build_dispatch_cmd("web_search", {"query": "hello world"})
    _check_dispatch_cmd("build: renders the SSOT template", cmd and "mios-web-search" in cmd, str(cmd))
    _check_dispatch_cmd("build: substitutes the required arg", cmd and "hello world" in cmd, str(cmd))
    _check_dispatch_cmd("build: applies the {arg=default} form", cmd and "-n 5" in cmd, str(cmd))

    _check_dispatch_cmd("build: an unknown verb yields None",
          C._build_dispatch_cmd("no_such_verb", {}) is None)

    _open_cat = dict(_CATALOG, open_app={
        "cmd": "MIOS_EXECUTION_SESSION={session=} mios-launch {name!}",
        "cmd_args": "MIOS_EXECUTION_SESSION={session=} mios-launch {name!}{args*}",
    })
    C.configure(verb_catalog=_open_cat)
    for uri in ("steam://rungameid/284160", "ms-settings:display", "shell:appsFolder\\Pkg!App"):
        ucmd = C._build_dispatch_cmd("open_app", {"name": uri})
        _check_dispatch_cmd(f"build: URI preserved verbatim ({uri})",
                            ucmd is not None and uri in ucmd, str(ucmd))
    _check_dispatch_cmd("build: POSIX path basename extracted",
                        "code" in (C._build_dispatch_cmd("open_app", {"name": "/usr/bin/code"}) or ""))
    _win_cmd = C._build_dispatch_cmd("open_app", {"name": "C:\\Windows\\notepad.exe"}) or ""
    _check_dispatch_cmd("build: Windows drive path basename extracted",
                        "notepad" in _win_cmd and "Windows" not in _win_cmd, _win_cmd)
    _dash_cmd = C._build_dispatch_cmd("open_app", {"name": "dark\u2011theme editor"}) or ""
    _check_dispatch_cmd("build: Unicode non-breaking hyphen normalized",
                        "dark-theme editor" in _dash_cmd, _dash_cmd)
    _wire()

def t_sandbox_profile_resolution():
    _wire()
    prof = C._dispatch_sandbox_profile("confined")
    _check_dispatch_cmd("profile: an explicit override resolves", prof is not None)
    _check_dispatch_cmd("profile: a read verb resolves too",
          C._dispatch_sandbox_profile("web_search") is not None)
    _check_dispatch_cmd("profile: an unknown verb still resolves (fail-closed in mios_sandbox)",
          C._dispatch_sandbox_profile("no_such_verb") is not None)

def t_sandbox_wrap_is_opt_in():
    """The OPT-IN gate is the safety property: an explicit [verbs.*].sandbox_profile,
    NOT the permission tier, is what admits a verb to bwrap. Wrapping a launch or
    OS-control verb on tier alone would break it."""
    _wire(enforce=False)
    prof = C._dispatch_sandbox_profile("confined")
    cmd, ws = C._sandbox_wrap_cmd("confined", "echo hi", prof)
    _check_dispatch_cmd("wrap: enforce OFF -> never wrapped", cmd == "echo hi" and ws is None,
          f"{cmd!r} {ws!r}")

    _wire(enforce=True)
    cmd, ws = C._sandbox_wrap_cmd("unconfined", "echo hi",
                                  C._dispatch_sandbox_profile("unconfined"))
    _check_dispatch_cmd("wrap: a write verb WITHOUT the explicit opt-in is never wrapped",
          cmd == "echo hi" and ws is None, f"{cmd!r} {ws!r}")

    cmd, ws = C._sandbox_wrap_cmd("selfconfined", "already-confined echo hi",
                                  C._dispatch_sandbox_profile("selfconfined"))
    _check_dispatch_cmd("wrap: a self-confining cmd is left alone",
          cmd == "already-confined echo hi" and ws is None, f"{cmd!r}")

    line = "echo already-confined | tee out; mios-run x"
    cmd, ws = C._sandbox_wrap_cmd("confined", line, C._dispatch_sandbox_profile("confined"))
    argv = shlex.split(cmd)
    _check_dispatch_cmd("wrap: an argument cannot opt out, and the whole line is inside",
          ws is not None and argv[0] == "mios-sandbox-exec" and argv[-3:] == ["bash", "-c", line], cmd)

def t_normalize_container_exec():
    _check_dispatch_cmd("normalize: docker -> podman",
          C.normalize_container_exec("docker exec -i c bash").startswith("podman"))
    _check_dispatch_cmd("normalize: code-server -> mios-agents",
          "mios-agents" in C.normalize_container_exec("podman exec -i code-server bash"))
    _check_dispatch_cmd("normalize: a tty flag is dropped",
          "--tty" not in C.normalize_container_exec("podman exec --tty c bash"))
    _check_dispatch_cmd("normalize: -i is preserved",
          "-i" in C.normalize_container_exec("podman exec -it c true"))
    _check_dispatch_cmd("normalize: a bare interactive shell becomes `true`",
          C.normalize_container_exec("podman exec -i c /bin/bash").endswith("true"))

def _main_dispatch_cmd():
    t_standalone_configuration()
    t_build_dispatch_cmd()
    t_sandbox_profile_resolution()
    t_sandbox_wrap_is_opt_in()
    t_normalize_container_exec()
    print(f"\n{_fails_dispatch_cmd} FAILED" if _fails_dispatch_cmd else "\nok")
    return 1 if _fails_dispatch_cmd else 0


def _run_extra_dispatch_cmd():
    import os
    _saved_env = dict(os.environ)
    try:
        return _main_dispatch_cmd()
    except SystemExit as _e:
        return _e.code if _e.code is not None else 0
    finally:
        os.environ.clear()
        os.environ.update(_saved_env)



# ==============================================================================
# Consolidated from test_mios_dispatch_redos.py (task_1006)
# ==============================================================================
# AI-hint: Regression test for the ReDoS in dispatch_cmd's podman-exec shell-stripper -- pins a wall-clock bound on a pathological input, not a pattern string.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/dispatch_cmd.py
"""Regression: the podman-exec stripper must not backtrack exponentially.

The flag-repetition group allowed a flag's ARGUMENT to start with '-', so
"-a -b" had two legal parses and the group backtracked exponentially (~1.64^n
measured) on model-controlled script text. The bound pinned here is wall-clock
on a pathological input rather than an assertion about the pattern string,
because the defect is behavioural; flags-with-arguments are pinned too, since
that is what the narrowed character class could plausibly break.
"""

import os
import re
import sys
import time
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

SRC = os.path.join(os.path.dirname(os.path.abspath(__file__)),
                   "mios_pipe/routing/dispatch_cmd.py")

def _shell_strip_pattern():
    """The live pattern, read from the shipped source.

    Extracted rather than imported: importing dispatch_cmd pulls the whole
    agent-pipe dependency tree, and this defect is in one literal.
    """
    with open(SRC, encoding="utf-8") as fh:
        body = fh.read()
    m = re.search(r"r'(\\b\(podman\\s\+exec.*?)',\n", body, re.S)
    if not m:
        raise AssertionError("the podman-exec stripper pattern was not found -- "
                             "renamed or restructured? Update this test.")
    return m.group(1)

class TestNoExponentialBacktracking(unittest.TestCase):
    def setUp(self):
        self.rx = re.compile(_shell_strip_pattern(),
                             re.IGNORECASE | re.MULTILINE)

    def test_a_pathological_input_stays_fast(self):
        # Pre-fix this took ~1.9s at n=32 and grew ~2.7x per +2. n=2000 would
        # not have finished in the lifetime of the process.
        s = "podman exec " + "-- " * 2000 + "!"
        t0 = time.time()
        self.rx.search(s)
        elapsed = time.time() - t0
        self.assertLess(elapsed, 1.0,
                        "shell-stripper took %.3fs on a 2000-repetition input -- "
                        "the backtracking regression is back" % elapsed)

    def test_growth_is_not_exponential(self):
        # Doubling the input must not square the time. A generous factor keeps
        # this stable on a loaded runner while still catching 1.64^n.
        def t(n):
            s = "podman exec " + "-- " * n + "!"
            t0 = time.time()
            self.rx.search(s)
            return time.time() - t0

        small, big = t(200), t(400)
        self.assertLess(big, max(small * 8, 0.5),
                        "doubling the input multiplied the time by %.1f" %
                        (big / small if small else 0))

class TestBehaviourUnchanged(unittest.TestCase):
    def setUp(self):
        self.rx = re.compile(_shell_strip_pattern(),
                             re.IGNORECASE | re.MULTILINE)

    def _strip(self, s):
        return self.rx.sub(r'\1 true', s)

    def test_a_bare_shell_is_neutralised(self):
        self.assertEqual(self._strip("podman exec -it mios-pgvector bash"),
                         "podman exec -it mios-pgvector true")
        self.assertEqual(self._strip("podman exec mios-forge sh"),
                         "podman exec mios-forge true")

    def test_flags_WITH_arguments_still_strip(self):
        # The fix narrowed the argument class to [^-\s]\S*, so these are the
        # cases most likely to break if it were narrowed wrongly.
        for src, want in (
            ("podman exec -i --user 1000 mios-ai /bin/bash",
             "podman exec -i --user 1000 mios-ai true"),
            ("podman exec -e FOO=bar mios-x zsh -l",
             "podman exec -e FOO=bar mios-x true"),
            ("podman exec --workdir /srv mios-y /bin/sh",
             "podman exec --workdir /srv mios-y true"),
        ):
            self.assertEqual(self._strip(src), want, src)

    def test_a_real_command_is_left_alone(self):
        for s in ("echo hello",
                  "podman exec -it mios-z bash -c 'ls'"):
            self.assertEqual(self._strip(s), s, s)


def _run_extra_dispatch_redos():
    import os
    _saved_env = dict(os.environ)
    try:
        import unittest
        suite = unittest.TestSuite()
        suite.addTests(unittest.defaultTestLoader.loadTestsFromTestCase(TestNoExponentialBacktracking))
        suite.addTests(unittest.defaultTestLoader.loadTestsFromTestCase(TestBehaviourUnchanged))
        res = unittest.TextTestRunner().run(suite)
        return 0 if res.wasSuccessful() else 1
    except SystemExit as _e:
        return _e.code if _e.code is not None else 0
    finally:
        os.environ.clear()
        os.environ.update(_saved_env)



def test_socket_unit_loopback_only():
    import importlib.util
    import ipaddress
    import os
    import re
    here = os.path.dirname(os.path.abspath(__file__))
    root = os.path.normpath(os.path.join(here, "..", "..", "..", ".."))
    sock_path = os.path.join(root, "usr", "lib", "systemd", "system", "mios-agent-pipe.socket")
    with open(sock_path, "r", encoding="utf-8") as fh:
        content = fh.read()
    # The tracked unit keeps the bake placeholders (5c3344d6e). Render it as the
    # bake does: every ${MIOS_*}, bare or with a :- fallback, from the SSOT exports
    # of this tree (its own resolver, never an installed copy).
    spec = importlib.util.spec_from_file_location(
        "_mios_toml_socket_tree", os.path.join(root, "usr", "lib", "mios", "mios_toml.py"))
    mios_toml = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mios_toml)
    exports = mios_toml.emit_exports(mios_toml.vendor_tree(root))
    placeholder = re.compile(r"\$\{(MIOS_[A-Z0-9_]+)(?::-[^}]*)?\}")
    missing = sorted({m.group(1) for m in placeholder.finditer(content)} - set(exports))
    assert not missing, f"unrendered placeholder(s): {missing}"
    rendered = placeholder.sub(lambda m: exports[m.group(1)], content)
    loopback, port = exports["MIOS_NETWORK_LOOPBACK"], exports["MIOS_PORTS_AGENT_PIPE"]
    assert ipaddress.ip_address(loopback).is_loopback, f"[network].loopback is not a loopback address: {loopback}"
    tcp = [line for line in rendered.splitlines()
           if line.startswith("ListenStream=") and not line.startswith("ListenStream=/")]
    portal = exports["MIOS_PORTS_PORTAL_TAILNET"]
    assert tcp == [f"ListenStream={loopback}:{port}", f"ListenStream={loopback}:{portal}"], \
        f"ListenStream must be [network].loopback with [ports].agent_pipe and portal_tailnet only, got {tcp}"
    assert f"\nListenStream={port}\n" not in rendered, f"bare {port} (0.0.0.0) prohibited"
    print("[PASS] mios-agent-pipe.socket binds TCP to loopback only (task_3562)")

def test_prompt_injection_ssot_defaults():
    import os
    try:
        import tomllib
    except ImportError:
        import tomli as tomllib
    here = os.path.dirname(os.path.abspath(__file__))
    toml_path = os.path.normpath(os.path.join(here, "..", "..", "..", "share", "mios", "mios.toml"))
    with open(toml_path, "rb") as fh:
        data = tomllib.load(fh)
    sec = data.get("security", {})
    assert sec.get("rule_of_two_mode") == "audit", f"expected audit, got {sec.get('rule_of_two_mode')}"
    assert sec.get("quarantine_mode") == "audit", f"expected audit, got {sec.get('quarantine_mode')}"
    assert sec.get("principal_bind_mode") == "audit", f"expected audit, got {sec.get('principal_bind_mode')}"
    assert sec.get("provenance_taint") is True, f"expected true, got {sec.get('provenance_taint')}"
    print("[PASS] prompt-injection defenses ship in audit mode with provenance_taint = true (task_3563 / Q17)")

def test_canonical_session_templates_preserve_literal_targets_and_arguments():
    import os,shlex,tomllib
    from pathlib import Path
    import mios_template
    root=Path(__file__).resolve().parents[4]
    catalog=tomllib.loads((root/"usr/share/mios/mios.toml").read_text())["verbs"]
    mios_dispatch.configure(verb_catalog=catalog)
    target="registered session; touch /must-not-run"
    command=mios_dispatch._build_dispatch_cmd("open_app",{"name":"Recorder","session":target,
        "args":["a file","$(touch /must-not-run)"]})
    argv=shlex.split(command)
    assert argv[0]=="MIOS_EXECUTION_SESSION="+target,argv
    assert argv[-4:]==["mios-launch","Recorder","a file","$(touch /must-not-run)"],argv
    default=shlex.split(mios_dispatch._build_dispatch_cmd("open_app",{"name":"Recorder"}))
    assert default[0]=="MIOS_EXECUTION_SESSION=",default
    query=shlex.split(mios_dispatch._build_dispatch_cmd("cu_window_list",{"session":target}))
    assert query[0]=="MIOS_EXECUTION_SESSION="+target and query[-3:]==["mios-computer-use","window-list","--json"],query
    _base_configure()
    print("[PASS] canonical launch/window tools preserve explicit session identity and literal arguments")

test_canonical_session_templates_preserve_literal_targets_and_arguments()

def test_launcher_receipt_preserved_without_fabricated_verification():
    import json
    from unittest.mock import AsyncMock, patch
    _base_configure()
    mios_dispatch.configure(verb_catalog={"launch_app": {"cmd": "mios-launch {name!}"},
        "cu_window_list":{"cmd":"mios-computer-use window-list --json"}})

    async def run_case(code, tool="launch_app", output=""):
        payload = {"exit_code": code, "stdout": output, "stderr": "fixture launcher diagnostic",
                   "operator_context": {"id": "fixture", "platform": "linux",
                                        "session_id": "fixture", "backend": "hyprland"}}
        class BrokerSocket:
            def __init__(self):
                self.sent = False
                self.closed = False
            def settimeout(self, value):
                pass
            def connect(self, path):
                assert path == "/nonexistent/launcher.sock"
            def sendall(self, data):
                assert data.startswith(b"CAPTURE_JSON: ")
            def recv(self, size):
                if self.sent:
                    return b""
                self.sent = True
                return json.dumps(payload).encode()
            def close(self):
                self.closed = True
        broker = BrokerSocket()
        with patch.object(mios_dispatch.os.path, "exists", return_value=True), \
             patch.object(mios_dispatch._socket, "socket", return_value=broker), \
             patch.object(mios_dispatch, "_dispatch_pdp_reason", return_value=None), \
             patch.object(mios_dispatch, "_dispatch_quota_reason", return_value=None), \
             patch.object(mios_dispatch, "_validate_enum_args", return_value=None), \
             patch.object(mios_dispatch, "_hitl_block_reason", return_value=None), \
             patch.object(mios_dispatch, "_hitl_gate", new=AsyncMock(return_value=None)), \
             patch.object(mios_dispatch, "_session_is_tainted", new=AsyncMock(return_value=(False, ""))), \
             patch.object(mios_dispatch, "_sandbox_wrap_cmd", side_effect=lambda t,c,p,**k: (c,None)):
            result = await mios_dispatch._dispatch_mios_verb_inner(
                tool, {"name": "OBS"} if tool=="launch_app" else {}, session_id=None)
        if tool=="cu_window_list" and len(output)>1048576:
            assert result["output"]=="" and result["exit_code"]==1 and not result["success"],result
            assert "safety bound" in result["stderr"],result
            return
        assert result["output"] == output, result
        assert result["operator_context"] == payload["operator_context"], result
        assert result["stderr"] == payload["stderr"], result
        assert result["exit_code"] == code and result["success"] == (code == 0), result
        assert broker.closed
    for code in (0, 1, 126):
        asyncio.run(run_case(code))
    structured=json.dumps({"windows":[{"title":"x"*7000}],"execution_target":{"id":"fixture","platform":"linux","session_id":"fixture","backend":"hyprland"}})
    asyncio.run(run_case(0,"cu_window_list",structured))
    asyncio.run(run_case(0,"cu_window_list","x"*1048577))
    print("[PASS] structured window/session JSON stays complete and oversize receipts fail closed")
    print("[PASS] launcher stdout/stderr/exit preserved; no invented window verification")


test_launcher_receipt_preserved_without_fabricated_verification()


def test_path_basename_does_not_collide_with_verb_catalog_and_open_url_blocks_unsafe_schemes():
    import importlib.util
    import json as _json
    import pathlib as _pathlib
    import subprocess as _subproc

    _base_configure()
    mios_dispatch.configure(verb_catalog=dict(_CATALOG, **{
        "open_app": {"cmd": "mios-launch {name!}"},
        "apps": {"cmd": "mios-apps"},
    }))
    cmd_path = mios_dispatch._build_dispatch_cmd("open_app", {"name": "/usr/bin/app"})
    assert cmd_path == "mios-launch app", repr(cmd_path)
    assert mios_dispatch._build_dispatch_cmd("open_app", {"name": "apps"}) is None

    repo_root = _pathlib.Path(__file__).resolve().parents[4]
    open_url_sh = repo_root / "usr" / "libexec" / "mios" / "mios-open-url"
    for bad in ("   ", "javascript:alert(1)", "  java\tscript:alert(1)", "vbscript:msgbox(1)", "data:text/html,hi"):
        cp = _subproc.run(["bash", str(open_url_sh), bad], capture_output=True, text=True, timeout=15)
        assert cp.returncode == 64, (bad, cp.returncode, cp.stderr)

    verbs_py = repo_root / "usr" / "share" / "mios" / "owui" / "tools" / "mios_verbs.py"
    spec = importlib.util.spec_from_file_location("mios_verbs_m2_test", verbs_py)
    if spec and spec.loader:
        mod = importlib.util.module_from_spec(spec)
        try:
            spec.loader.exec_module(mod)
        except ImportError:
            mod = None
        if mod is not None:
            tools = mod.Tools()
            for bad in ("", "   ", "javascript:alert(1)", "  java\tscript:alert(1)", "vbscript:msgbox(1)", "data:text/html,hi"):
                out = _json.loads(asyncio.run(tools.open_url(bad)))
                assert out.get("success") is False, (bad, out)


def test_conductor_exec_scrubs_ambient_secrets_and_closes_fds():
    """Task #3418: conductor._run_exec strips ambient secret env vars, redacts stderr, and keeps FD_CLOEXEC."""
    import os as _os
    import sys as _sys
    from unittest.mock import patch as _patch
    from mios_pipe.routing import conductor as _conductor

    sentinel = "conductor-secret-" + "99887766"
    r_fd, w_fd = _os.pipe()
    try:
        probe = (
            "import json, os, sys; "
            f"closed = False\n"
            f"try:\n os.fstat({r_fd})\n"
            f"except OSError:\n closed = True\n"
            f"sys.stderr.write('Authorization: Bearer {sentinel}\\n')\n"
            "print(json.dumps({'closed': closed, 'has_pw': 'MIOS_PORTAL_PASSWORD' in os.environ, "
            "'has_gh': 'GH_TOKEN' in os.environ}))"
        )
        with _patch.object(_conductor, "_allowed_exec_commands", return_value=frozenset({_sys.executable})), \
             _patch.dict(_os.environ, {"MIOS_PORTAL_PASSWORD": sentinel, "GH_TOKEN": sentinel}, clear=False):
            res = asyncio.run(_conductor._run_exec([_sys.executable, "-c", probe], timeout=10.0))
        assert res["success"] is True, res
        data = __import__("json").loads(res["output"])
        assert data["closed"] is True, data
        assert data["has_pw"] is False and data["has_gh"] is False, data
        assert sentinel not in res["error"] and "[REDACTED]" in res["error"], res
    finally:
        for fd in (r_fd, w_fd):
            try:
                _os.close(fd)
            except OSError:
                pass


def test_policy_arbiter_default_dispatch_chokepoint():
    import mios_policy

    orig_url = mios_dispatch._HITL_ARBITER_URL
    orig_verdict = mios_dispatch._hitl_arbiter_verdict
    orig_block = mios_dispatch._hitl_block_reason
    orig_pdp = mios_dispatch._dispatch_pdp_reason
    orig_quota = mios_dispatch._dispatch_quota_reason
    orig_enum = mios_dispatch._validate_enum_args
    orig_gate = mios_dispatch._hitl_gate
    orig_bounded = mios_dispatch._dispatch_bounded
    orig_pending_hash = mios_dispatch._pending_hash
    orig_record_pending = mios_dispatch._hitl_record_pending

    executed = []
    async def _run_bounded(tool, args, *, session_id=None):
        executed.append(tool)
        return {"success": True, "output": f"ran:{tool}", "exit_code": 0}

    class _StubClient:
        def __init__(self, body=None, exc=None):
            self.body = body
            self.exc = exc
            self.urls = []

        async def post(self, url, json=None, timeout=None):
            self.urls.append(url)
            if self.exc:
                raise self.exc
            body = self.body
            class _Resp:
                status_code = 200
                content = b"x"
                def json(self):
                    return body
            return _Resp()

    try:
        _base_configure()
        assert mios_policy._HITL_ARBITER_URL.startswith("http://127.0.0.1:"), mios_policy._HITL_ARBITER_URL
        mios_dispatch._HITL_ARBITER_URL = mios_policy._HITL_ARBITER_URL
        mios_dispatch._hitl_arbiter_verdict = mios_policy._hitl_arbiter_verdict
        mios_dispatch._hitl_block_reason = lambda tool, args: None
        mios_dispatch._dispatch_pdp_reason = lambda tool: None
        mios_dispatch._dispatch_quota_reason = lambda tool: None
        mios_dispatch._validate_enum_args = lambda t, a: None
        mios_dispatch._hitl_gate = _aret_none
        mios_dispatch._dispatch_bounded = _run_bounded
        mios_dispatch._pending_hash = lambda tool, args: "h1"
        mios_dispatch._hitl_record_pending = lambda *a, **k: None

        # 1) Arbiter up + deny gates dangerous verb before execution.
        deny_client = _StubClient(body={"allow": False, "reason": "arbiter denied"})
        async def _get_deny(): return deny_client
        mios_policy.configure(
            verb_catalog={"powershell_run": {"permission": "interactive"}},
            get_client=_get_deny,
        )
        res_deny = asyncio.run(mios_dispatch.dispatch_mios_verb("powershell_run", {"command": "id"}, session_id="s1"))
        assert res_deny.get("hitl_blocked") is True and res_deny.get("exit_code") == 126, res_deny
        assert "arbiter denied" in res_deny.get("stderr", ""), res_deny
        assert executed == [] and deny_client.urls == [mios_policy._HITL_ARBITER_URL], (executed, deny_client.urls)

        # 2) Arbiter down refuses dangerous verb (fail-closed) and marks degraded.
        down_client = _StubClient(exc=ConnectionRefusedError("down"))
        async def _get_down(): return down_client
        mios_policy.configure(get_client=_get_down)
        res_down = asyncio.run(mios_dispatch.dispatch_mios_verb("powershell_run", {"command": "id"}, session_id="s1"))
        assert res_down.get("hitl_blocked") is True and res_down.get("exit_code") == 126, res_down
        assert "unreachable" in res_down.get("stderr", ""), res_down
        assert mios_policy.arbiter_degraded()["degraded"] is True
        assert executed == [], executed

        # 3) Arbiter malformed HTTP 200 refuses dangerous verb (fail-closed).
        mal_client = _StubClient(body={})
        async def _get_mal(): return mal_client
        mios_policy.configure(get_client=_get_mal)
        res_mal = asyncio.run(mios_dispatch.dispatch_mios_verb("powershell_run", {"command": "id"}, session_id="s1"))
        assert res_mal.get("hitl_blocked") is True and res_mal.get("exit_code") == 126, res_mal
        assert "malformed verdict" in res_mal.get("stderr", ""), res_mal
        assert executed == [], executed

        # 4) Arbiter up + explicit allow executes verb and clears degraded state.
        allow_client = _StubClient(body={"allow": True})
        async def _get_allow(): return allow_client
        mios_policy.configure(get_client=_get_allow)
        res_ok = asyncio.run(mios_dispatch.dispatch_mios_verb("powershell_run", {"command": "id"}, session_id="s1"))
        assert res_ok.get("success") is True and executed == ["powershell_run"], (res_ok, executed)
        assert mios_policy.arbiter_degraded()["degraded"] is False
        print("[PASS] dispatch_mios_verb consults default policy arbiter and fails closed (task_926)")
    finally:
        mios_dispatch._HITL_ARBITER_URL = orig_url
        mios_dispatch._hitl_arbiter_verdict = orig_verdict
        mios_dispatch._hitl_block_reason = orig_block
        mios_dispatch._dispatch_pdp_reason = orig_pdp
        mios_dispatch._dispatch_quota_reason = orig_quota
        mios_dispatch._validate_enum_args = orig_enum
        mios_dispatch._hitl_gate = orig_gate
        mios_dispatch._dispatch_bounded = orig_bounded
        mios_dispatch._pending_hash = orig_pending_hash
        mios_dispatch._hitl_record_pending = orig_record_pending
        _base_configure()


def _run_all_folded_dispatch_suites():
    test_policy_arbiter_default_dispatch_chokepoint()
    test_socket_unit_loopback_only()
    test_prompt_injection_ssot_defaults()
    test_conductor_exec_scrubs_ambient_secrets_and_closes_fds()
    rc = _run_extra_dispatch_cmd()
    if rc not in (None, 0):
        import sys
        sys.exit(f"Folded test suite failed: exit code {rc}")
    rc = _run_extra_dispatch_redos()
    if rc not in (None, 0):
        import sys
        sys.exit(f"Folded test suite failed: exit code {rc}")


test_path_basename_does_not_collide_with_verb_catalog_and_open_url_blocks_unsafe_schemes()
_run_all_folded_dispatch_suites()


# Characterize the real SSOT verb catalog after the isolated dispatch fixtures.
import contextlib, io, pathlib, re, tomllib, unittest

ROOT = pathlib.Path(__file__).resolve().parents[4]
TOML = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
GOLD = TOML.get("tests", {}).get("dispatch_golden", {})
CASES = GOLD.get("case", [])
EVAL_RE = re.compile(r"(?<![\w.])(eval|exec)\s*\(|\bos\.system\b|\bshell\s*=\s*True")


def build(verb, args):
    with contextlib.redirect_stderr(io.StringIO()), contextlib.redirect_stdout(io.StringIO()):
        from mios_pipe.routing import dispatch_cmd as dc
        dc.configure(verb_catalog=TOML["verbs"])
        return dc._build_dispatch_cmd(verb, dict(args))


def tokens(cmd):
    return shlex.split(cmd)


def check_case(c, cmd):
    """Return an error string, or None when `cmd` satisfies the golden case."""
    if c.get("reject"):
        return None if cmd is None else f"{c['verb']}: expected reject, got {cmd!r}"
    if cmd is None:
        return f"{c['verb']}: expected {c['argv']}, got reject"
    if tokens(cmd) != c["argv"]:
        return f"{c['verb']}: {tokens(cmd)} != {c['argv']}"
    return None


class Golden(unittest.TestCase):
    def test_golden_present(self):
        self.assertGreaterEqual(len(CASES), 24, "mios.toml [[tests.dispatch_golden.case]] missing")
        self.assertTrue(any(c.get("reject") for c in CASES))
        self.assertTrue(any(not c.get("reject") for c in CASES))

    def test_every_case(self):
        self.assertTrue(CASES)
        for c in CASES:
            with self.subTest(verb=c["verb"], args=c["args"]):
                self.assertIsNone(check_case(c, build(c["verb"], c["args"])))

    def test_injection_is_one_inert_token(self):
        meta = re.compile(r"[;&|`$\n]")
        seen = 0
        for c in CASES:
            payload = next((str(v) for v in c["args"].values() if isinstance(v, str) and meta.search(v)), None)
            if payload is None or c.get("reject") or not c["verb"].startswith(("web_", "open_", "pc_key", "pkg", "text_create")):
                continue
            seen += 1
            cmd = build(c["verb"], c["args"])
            self.assertIn(payload, tokens(cmd), c["verb"])  # whole payload is a single argv word
        self.assertGreaterEqual(seen, 5)

    def test_zero_eval_on_dispatch_path(self):
        files = GOLD.get("no_eval_files", [])
        self.assertTrue(files)
        for f in files:
            code = "\n".join(l.split("#", 1)[0] for l in (ROOT / f).read_text().splitlines())
            self.assertIsNone(EVAL_RE.search(code), f)

    # negative controls: the oracle itself must catch a regression
    def test_negative_mutated_expectation_is_caught(self):
        c = dict(next(x for x in CASES if x["verb"] == "pc_key" and x["args"]["key"] == "Enter"))
        c["argv"] = ["mios-pc-control", "key", "Enter", "extra"]
        self.assertIsNotNone(check_case(c, build(c["verb"], c["args"])))

    def test_negative_unquoted_injection_is_caught(self):
        c = {"verb": "web_search", "argv": ["mios-web-search", "-n", "5", "--fanout", "2", "a; rm -rf /"]}
        self.assertIsNotNone(check_case(c, "mios-web-search -n 5 --fanout 2 a; rm -rf /"))

    def test_negative_accepting_a_rejected_verb_is_caught(self):
        self.assertIsNotNone(check_case({"verb": "x", "reject": True}, "mios-x"))

    def test_negative_eval_detector_fires(self):
        for bad in ("eval(cmd)", "os.system(c)", "subprocess.run(c, shell=True)"):
            self.assertTrue(EVAL_RE.search(bad), bad)

if __name__ == "__main__":
    suite = unittest.defaultTestLoader.loadTestsFromTestCase(Golden)
    if not unittest.TextTestRunner().run(suite).wasSuccessful():
        raise SystemExit(1)
