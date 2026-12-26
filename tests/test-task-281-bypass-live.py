#!/usr/bin/env python3
# AI-hint: task_281 follow-up: [routing].prefilter_conversational_bypass_mode is live on the
# request path (refine -> ensure_action_route -> Kernel.handle -> Router.route), not only in
# the unused classify_intent. Child interpreters use the real config layer and real modules.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/router.py, usr/lib/mios/agent-pipe/mios_pipe/routing/classify.py, refine.py;
#             usr/lib/mios/agent-pipe/mios_pipe/kernel/config.py; tests/test-task-281-router-plane-keys.py.
"""Run as `python3 tests/test-task-281-bypass-live.py`; stdlib only, offline.

Only the model HTTP call and the inference-lane picker are stubbed. Everything
between is real: config.py's layered [routing] read, refine_intent, the tool
catalogue promotion, Kernel.handle, Router.route, Dispatcher.run. The child
prints which dispatcher mode ran for each turn.
"""
from __future__ import annotations

import asyncio, json, os, pathlib, subprocess, sys, tempfile, unittest

_ROOT = pathlib.Path(__file__).resolve().parents[1]
_AGENT_PIPE = _ROOT / "usr" / "lib" / "mios" / "agent-pipe"
_TREE_LIB = _ROOT / "usr" / "lib" / "mios"
_VENDOR = _ROOT / "usr" / "share" / "mios" / "mios.toml"

CHILD = r'''
import asyncio, json, sys
sys.modules["psycopg"] = None
import mios_config as c
from mios_pipe.routing import refine as mr, toolcatalogue as toolcat
from mios_pipe.routing.router import Router
from mios_pipe.routing.dispatcher import Dispatcher
from mios_pipe.kernel.kernel import Kernel

scenario = json.loads(sys.argv[1])
class Resp:
    status_code = 200
    text = ""
    def __init__(self, c): self._c = c
    def json(self): return {"choices": [{"message": {"content": self._c}}]}
class Client:
    def __init__(self, *a, **k): pass
    async def __aenter__(self): return self
    async def __aexit__(self, *a): return False
    async def post(self, url, **kw):
        if scenario["timeout"]:
            raise asyncio.TimeoutError()
        return Resp(json.dumps(scenario["verdict"]))
async def backend(endpoint, model, **kw): return endpoint, model
mr.httpx.AsyncClient = Client
mr._pick_inference_backend = backend
mr._env_grounding = lambda: ""
mr._deterministic_action_route = lambda t: None
async def no_domain(t): return None
import logging
mr.configure(logger=logging.getLogger("t281"), agent_registry={}, verb_catalog={"open_url": {"sig": "url"}},
             over_global_ceiling=lambda: False, resolve_verb_key=lambda n: n,
             route_domain=no_domain, db_fire=lambda *a, **k: None,
             db_post=lambda *a, **k: None, db_create=lambda *a, **k: {},
             refine_enabled=True, refine_model="m", refine_endpoint="http://stub.local",
             refine_max_tokens=200, refine_timeout_s=5, refine_attempts=1,
             os_control_verbs_rendered="", browser_action_alt="", web_search_triggers=[],
             web_search_contexts=[], remember_triggers=[], fastpath_verbs=frozenset(),
             routing_enable=False, routing_domains={})
ran = []
async def handler(decision, **ctx):
    ran.append(decision.to_dict()); return decision.mode
kernel = Kernel(router=Router(), dispatcher=Dispatcher(
    {m: handler for m in ("chat", "dispatch", "multi_task", "dag", "agent")}))
async def turn(text):
    refined = await mr.refine_intent(text, None)
    refined = toolcat.ensure_action_route(refined, text, None, {})
    return await kernel.handle(refined)
mode = asyncio.run(turn(scenario["text"]))
print(json.dumps({"config_mode": c.PREFILTER_CONVERSATIONAL_BYPASS_MODE, "mode": mode,
                  "decision": ran[0] if ran else None}))
'''

CHAT = {"intent": "chat", "refined_text": "hello there", "reply": "Hi!",
        "web": False, "news": False, "local_state": False}
TOOL = {"intent": "dispatch", "refined_text": "open example.org", "tool": "open_url",
        "args": {"url": "https://example.org"}, "web": False, "news": False,
        "local_state": False}


def run(host_toml="", env=None, verdict=CHAT, text="hello there", timeout=False):
    with tempfile.TemporaryDirectory(prefix="mios-t281b-") as tmp:
        host = pathlib.Path(tmp) / "host.toml"
        host.write_text(host_toml, encoding="utf-8")
        e = {k: v for k, v in os.environ.items() if not k.startswith(("MIOS_", "PYTHON"))}
        e.update(HOME=tmp, XDG_CONFIG_HOME=tmp, PYTHONDONTWRITEBYTECODE="1",
                 PYTHONPATH=os.pathsep.join([str(_AGENT_PIPE), str(_TREE_LIB)]),
                 MIOS_TOML_ROOT=str(_ROOT), MIOS_VENDOR_TOML=str(_VENDOR),
                 MIOS_HOST_TOML=str(host), MIOS_USER_TOML="/dev/null",
                 MIOS_VENDOR_TOML_D=tmp + "/v.d", MIOS_HOST_TOML_D=tmp + "/h.d",
                 MIOS_USER_TOML_D=tmp + "/u.d", MIOS_DB_AUTHORITATIVE="false")
        e.update(env or {})
        p = subprocess.run([sys.executable, "-c", CHILD, json.dumps(
            {"verdict": verdict, "text": text, "timeout": timeout})],
            env=e, capture_output=True, text=True, timeout=90)
    assert p.returncode == 0, p.stderr
    out = json.loads(p.stdout.strip().splitlines()[-1])
    out["stderr"] = p.stderr
    return out


OFF = '[routing]\nprefilter_conversational_bypass_mode = "off"\n'


class BypassModeIsLive(unittest.TestCase):
    def test_shipped_value_keeps_a_conversation_on_the_chat_path(self):
        out = run()
        self.assertEqual(out["config_mode"], "model")
        self.assertEqual(out["mode"], "chat")

    def test_off_sends_the_same_conversation_through_the_agent_pipeline(self):
        out = run(OFF)
        self.assertEqual((out["config_mode"], out["mode"]), ("off", "agent"))
        self.assertIn("bypass disabled", out["decision"]["reason"])

    def test_env_alias_also_turns_it_off(self):
        out = run(env={"MIOS_PREFILTER_CONVERSATIONAL_BYPASS_MODE": "off"})
        self.assertEqual(out["mode"], "agent")

    def test_tool_style_turn_is_unchanged_by_either_mode(self):
        for toml in ("", OFF):
            with self.subTest(toml=toml):
                self.assertEqual(run(toml, verdict=TOOL, text="open example.org")["mode"],
                                 "dispatch")


class NegativeControls(unittest.TestCase):
    def test_invalid_value_warns_and_keeps_the_shipped_behaviour(self):
        for bad in ('"banana"', "true"):
            with self.subTest(value=bad):
                out = run(f"[routing]\nprefilter_conversational_bypass_mode = {bad}\n")
                self.assertEqual((out["config_mode"], out["mode"]), ("model", "chat"))
                self.assertIn("routing: rejected [routing].prefilter_conversational_bypass_mode",
                              out["stderr"])

    def test_classifier_timeout_degrades_open_under_both_modes(self):
        for toml in ("", OFF):
            with self.subTest(toml=toml):
                out = run(toml, timeout=True)
                self.assertEqual(out["mode"], "agent")  # no verdict -> full pipeline, no crash
                self.assertIn("unclassified", out["decision"]["reason"])

    def test_off_cannot_be_bypassed_by_a_reply_in_the_verdict(self):
        out = run(OFF)
        self.assertNotEqual(out["mode"], "chat")


if __name__ == "__main__":
    unittest.main(verbosity=2)
