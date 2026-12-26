#!/usr/bin/env python3
# AI-hint: Two-sided behaviour tests for task_281: the [routing] keys router_ctx,
# prefilter_classify_timeout_s and prefilter_conversational_bypass_mode reach the
# agent-pipe layer-1 classify calls through the real layered mios.toml loader,
# and unusable values are rejected (logged, legacy default restored, no crash).
# AI-related: usr/share/mios/mios.toml, usr/lib/mios/agent-pipe/mios_pipe/kernel/config.py
#             agent-pipe mios_pipe/routing/classify.py.
"""task_281: three [routing] key families read by the agent-pipe classify plane.

Every behaviour case runs a child interpreter against the shipped vendor
mios.toml, the real tier loader, the real config layer and the real
classify_intent / _route_domain call sites. A private host tier and the child
environment plant the values under test; only the HTTP client and the
inference-lane picker are faked. The child reports what each classify call
actually sent (timeout and user text), so a value that is read but never used
fails here.

Positive controls: shipped and overridden values change what the calls send.
Negative controls: unusable values are rejected with a warning, and each call
keeps its legacy budget (ROUTER_TIMEOUT_S / PLANNER_TIMEOUT_S, the 2000-char
head, the "model" bypass mode). A value that crashed config import in the first
draft of this change (router_ctx = inf from the environment) must not.
"""

from __future__ import annotations

import json
import os
import pathlib
import subprocess
import sys
import tempfile
import tomllib
import unittest

_ROOT = pathlib.Path(__file__).resolve().parents[1]
_AGENT_PIPE = _ROOT / "usr" / "lib" / "mios" / "agent-pipe"
_TREE_LIB = _ROOT / "usr" / "lib" / "mios"
_VENDOR = _ROOT / "usr" / "share" / "mios" / "mios.toml"


# The tier loader config.py imports: mios_db_config, which imports the other two.
_LOADER_MODULES = ("mios_db_config.py", "mios_toml.py", "mios_db_login.py")


def _loader_dirs() -> list:
    """Where the child imports the tier loader (_LOADER_MODULES) from. The
    tree's own copies always win. The installed /usr/lib/mios is appended when
    the tree lacks any of them, as in a partial archive of agent-pipe +
    mios_toml.py + mios.toml: without it config.py silently loads no [routing]
    table and every case would fail on the harness check, not on the keys.
    If neither location has them, the harness check in _probe fails the test."""
    dirs = [str(_TREE_LIB)]
    if not all((_TREE_LIB / name).is_file() for name in _LOADER_MODULES):
        dirs.append("/usr/lib/mios")
    return dirs


_SSOT = tomllib.loads(_VENDOR.read_text(encoding="utf-8"))
_LONG_TEXT = "x" * 3000

# The child: real config + real classify call sites; fake transport only.
_CHILD = r'''
import asyncio, json, sys
sys.modules["psycopg"] = None          # the optional DB is unavailable offline
import mios_config as c
from mios_pipe.routing import classify as live

verdict, text = sys.argv[1], sys.argv[2]
calls = []

class Response:
    status_code = 200
    def __init__(self, content):
        self._content = content
    def json(self):
        return {"choices": [{"message": {"content": self._content}}]}

class Client:
    def __init__(self, *args, **kwargs):
        self.timeout = kwargs.get("timeout")
    async def __aenter__(self):
        return self
    async def __aexit__(self, *args):
        return False
    async def post(self, url, **kwargs):
        body = kwargs["json"]
        name = ((body.get("response_format") or {}).get("json_schema") or {}).get("name")
        which = {"mios_route": "classify_intent", "route": "_route_domain"}.get(name, name)
        calls.append({"call": which, "timeout": self.timeout,
                      "user_chars": len(body["messages"][1]["content"])})
        return Response(verdict if which == "classify_intent" else '{"domain": "web"}')

async def backend(endpoint, model, **kwargs):
    return endpoint, model

async def no_card():
    return None

live._pick_inference_backend = backend
live._leading_card = no_card
live.httpx.AsyncClient = Client
live.configure(verb_catalog={"web_search": {}},
               routing_domains={"web": {"desc": "web research", "verbs": ["web_search"]}},
               routing_enable=True,
               db_create=lambda *a, **k: {}, db_post=lambda row: row,
               db_fire=lambda row: None)
intent = asyncio.run(live.classify_intent(text))
domain = asyncio.run(live._route_domain(text))
names = ("PREFILTER_CLASSIFY_TIMEOUT_S", "ROUTER_CTX", "PREFILTER_CLASSIFY_INPUT_CHARS",
         "PREFILTER_CONVERSATIONAL_BYPASS_MODE")
print(json.dumps({
    "config": {n: getattr(c, n, "<missing>") for n in names},
    "legacy": {"classify_intent": c.ROUTER_TIMEOUT_S, "_route_domain": c.PLANNER_TIMEOUT_S},
    "canary_router_model": c.ROUTER_MODEL,
    "intent": intent, "domain": domain,
    "calls": {call["call"]: call for call in calls},
    "n_calls": len(calls)}))
'''


class _ChildHarness(unittest.TestCase):
    """Runs the child with a private host tier and a scrubbed environment."""

    def _probe(self, host_toml: str = "", env: dict | None = None,
               text: str = _LONG_TEXT,
               verdict: str = '{"action": "chat", "reply": "hi"}') -> dict:
        with tempfile.TemporaryDirectory(prefix="mios-t281-") as tmp:
            host = pathlib.Path(tmp) / "host.toml"
            host.write_text(host_toml, encoding="utf-8")
            child_env = {k: v for k, v in os.environ.items()
                         if not k.startswith(("MIOS_", "PYTHON"))}
            child_env.update(
                HOME=tmp, XDG_CONFIG_HOME=tmp, PYTHONDONTWRITEBYTECODE="1",
                PYTHONPATH=os.pathsep.join([str(_AGENT_PIPE), *_loader_dirs()]),
                MIOS_TOML_ROOT=str(_ROOT), MIOS_VENDOR_TOML=str(_VENDOR),
                MIOS_HOST_TOML=str(host), MIOS_USER_TOML="/dev/null",
                MIOS_VENDOR_TOML_D=tmp + "/vendor.d", MIOS_HOST_TOML_D=tmp + "/host.d",
                MIOS_USER_TOML_D=tmp + "/user.d", MIOS_DB_AUTHORITATIVE="false")
            child_env.update(env or {})
            proc = subprocess.run([sys.executable, "-c", _CHILD, verdict, text],
                                  env=child_env, capture_output=True, text=True,
                                  timeout=60)
        self.assertEqual(proc.returncode, 0,
                         f"child crashed (config import must never crash):\n{proc.stderr}")
        out = json.loads(proc.stdout)
        out["stderr"] = proc.stderr
        # Assert the harness did work: the real loader read the shipped SSOT,
        # and both classify calls reached the transport.
        self.assertEqual(out["canary_router_model"], _SSOT["ai"]["micro_model"],
                         "harness: the real config layer did not load the shipped mios.toml")
        self.assertEqual(out["n_calls"], 2, f"harness: expected both classify calls, got {out}")
        self.assertEqual(set(out["calls"]), {"classify_intent", "_route_domain"})
        return out

    def _timeouts(self, out) -> dict:
        return {name: call["timeout"] for name, call in out["calls"].items()}

    def _user_chars(self, out) -> dict:
        return {name: call["user_chars"] for name, call in out["calls"].items()}

    def _assert_legacy_timeouts(self, out, msg):
        self.assertEqual(self._timeouts(out),
                         {k: float(v) for k, v in out["legacy"].items()}, msg)

    def _assert_rejected(self, out, where):
        self.assertIn(f"routing: rejected {where}=", out["stderr"],
                      f"{where}: an unusable value was dropped without a warning")


class ShippedSsotReachesTheCalls(_ChildHarness):
    """Positive: the vendor values are what both live classify calls send."""

    def test_shipped_values_reach_both_classify_calls(self):
        routing = _SSOT["routing"]
        out = self._probe()
        want_t = float(routing["prefilter_classify_timeout_s"])
        self.assertEqual(self._timeouts(out),
                         {"classify_intent": want_t, "_route_domain": want_t},
                         "a classify call ignored [routing].prefilter_classify_timeout_s")
        self.assertEqual(out["config"]["PREFILTER_CLASSIFY_TIMEOUT_S"], want_t)
        self.assertNotEqual(want_t, float(out["legacy"]["_route_domain"]),
                            "the shipped value equals the legacy budget, so this "
                            "case cannot tell them apart")
        self.assertEqual(out["config"]["ROUTER_CTX"], routing["router_ctx"])
        self.assertEqual(self._user_chars(out),
                         {"classify_intent": 2000, "_route_domain": 2000})
        self.assertEqual(out["config"]["PREFILTER_CONVERSATIONAL_BYPASS_MODE"],
                         routing["prefilter_conversational_bypass_mode"])
        self.assertEqual(out["intent"], {"action": "chat", "reply": "hi"})
        self.assertNotIn("routing: rejected", out["stderr"])


class OverridesChangeBehaviour(_ChildHarness):
    """Positive: a non-default value at any layer changes what the calls send."""

    def test_host_tier_timeout_reaches_both_calls(self):
        out = self._probe("[routing]\nprefilter_classify_timeout_s = 2.5\n")
        self.assertEqual(self._timeouts(out),
                         {"classify_intent": 2.5, "_route_domain": 2.5})

    def test_router_ctx_caps_the_classify_input(self):
        out = self._probe("[routing]\nrouter_ctx = 1024\n")
        self.assertEqual(self._user_chars(out),
                         {"classify_intent": 512, "_route_domain": 512},
                         "a classify call ignored [routing].router_ctx")
        self.assertEqual(out["config"]["ROUTER_CTX"], 1024)

    def test_router_ctx_never_raises_the_legacy_head(self):
        out = self._probe("[routing]\nrouter_ctx = 65536\n")
        self.assertEqual(self._user_chars(out),
                         {"classify_intent": 2000, "_route_domain": 2000})

    def test_router_ctx_floor_keeps_a_prompt(self):
        out = self._probe("[routing]\nrouter_ctx = 10\n")
        self.assertEqual(self._user_chars(out),
                         {"classify_intent": 256, "_route_domain": 256})

    def test_bypass_off_turns_a_chat_verdict_into_agent(self):
        out = self._probe('[routing]\nprefilter_conversational_bypass_mode = "off"\n',
                          text="hello there")
        self.assertEqual(out["intent"]["action"], "agent")
        self.assertNotIn("reply", out["intent"])

    def test_bypass_off_leaves_other_verdicts_alone(self):
        verdict = '{"action": "dispatch", "tool": "web_search", "args": {}, "reason": "r"}'
        out = self._probe('[routing]\nprefilter_conversational_bypass_mode = "off"\n',
                          text="search the web", verdict=verdict)
        self.assertEqual(out["intent"], json.loads(verdict))

    def test_bypass_mode_is_case_and_space_insensitive(self):
        out = self._probe('[routing]\nprefilter_conversational_bypass_mode = "  OFF "\n',
                          text="hello there")
        self.assertEqual(out["config"]["PREFILTER_CONVERSATIONAL_BYPASS_MODE"], "off")
        self.assertEqual(out["intent"]["action"], "agent")

    def test_canonical_env_wins_over_the_toml(self):
        out = self._probe("[routing]\nprefilter_classify_timeout_s = 2.5\n",
                          env={"MIOS_ROUTING_PREFILTER_CLASSIFY_TIMEOUT_S": "11"})
        self.assertEqual(self._timeouts(out),
                         {"classify_intent": 11.0, "_route_domain": 11.0})

    def test_alias_env_names_are_honoured(self):
        out = self._probe(env={"MIOS_PREFILTER_CLASSIFY_TIMEOUT_S": "4",
                               "MIOS_ROUTER_CTX": "1024",
                               "MIOS_PREFILTER_CONVERSATIONAL_BYPASS_MODE": "off"},
                          text="hello there " * 300)
        self.assertEqual(self._timeouts(out),
                         {"classify_intent": 4.0, "_route_domain": 4.0})
        self.assertEqual(self._user_chars(out),
                         {"classify_intent": 512, "_route_domain": 512})
        self.assertEqual(out["intent"]["action"], "agent")


class UnusableValuesAreRejected(_ChildHarness):
    """Negative: bad values are logged, skipped, and never crash or take effect."""

    def test_bad_timeouts_restore_each_calls_legacy_budget(self):
        for bad in ('"banana"', "0", "-3", "true"):
            with self.subTest(value=bad):
                out = self._probe(f"[routing]\nprefilter_classify_timeout_s = {bad}\n")
                self.assertIsNone(out["config"]["PREFILTER_CLASSIFY_TIMEOUT_S"])
                self._assert_legacy_timeouts(out, f"timeout {bad} was not rejected")
                self._assert_rejected(out, "[routing].prefilter_classify_timeout_s")

    def test_non_finite_toml_values_never_take_effect(self):
        # The tier loader drops a non-finite TOML float before config sees it
        # (the key arrives absent, so no warning is expected here); the outcome
        # must still be the legacy budget and head, never a crash.
        for bad in ("nan", "inf", "-inf"):
            with self.subTest(value=bad):
                out = self._probe(f"[routing]\nprefilter_classify_timeout_s = {bad}\n"
                                  f"router_ctx = {bad}\n")
                self._assert_legacy_timeouts(out, f"timeout {bad} took effect")
                self.assertEqual(self._user_chars(out),
                                 {"classify_intent": 2000, "_route_domain": 2000})

    def test_non_finite_env_values_are_rejected(self):
        # Env values reach config verbatim. int(float("inf")) crashed config
        # import in the first draft of this change.
        routing = _SSOT["routing"]
        want_t = float(routing["prefilter_classify_timeout_s"])
        for bad in ("inf", "nan", "-inf", "1e400"):
            with self.subTest(value=bad):
                out = self._probe(env={"MIOS_ROUTING_PREFILTER_CLASSIFY_TIMEOUT_S": bad,
                                       "MIOS_ROUTING_ROUTER_CTX": bad})
                self.assertEqual(self._timeouts(out),
                                 {"classify_intent": want_t, "_route_domain": want_t})
                self.assertEqual(out["config"]["ROUTER_CTX"], routing["router_ctx"])
                self._assert_rejected(out, "MIOS_ROUTING_PREFILTER_CLASSIFY_TIMEOUT_S")
                self._assert_rejected(out, "MIOS_ROUTING_ROUTER_CTX")

    def test_legacy_budget_is_per_call(self):
        out = self._probe('[routing]\nprefilter_classify_timeout_s = "banana"\n',
                          env={"MIOS_AGENT_PIPE_ROUTER_TIMEOUT_S": "17",
                               "MIOS_AGENT_PIPE_PLANNER_TIMEOUT_S": "19"})
        self.assertEqual(self._timeouts(out),
                         {"classify_intent": 17.0, "_route_domain": 19.0})

    def test_bad_env_falls_back_to_the_toml(self):
        out = self._probe(env={"MIOS_ROUTING_PREFILTER_CLASSIFY_TIMEOUT_S": "banana"})
        want_t = float(_SSOT["routing"]["prefilter_classify_timeout_s"])
        self.assertEqual(self._timeouts(out),
                         {"classify_intent": want_t, "_route_domain": want_t})
        self._assert_rejected(out, "MIOS_ROUTING_PREFILTER_CLASSIFY_TIMEOUT_S")

    def test_bad_router_ctx_restores_the_legacy_head(self):
        for bad in ('"banana"', "0", "-100", "1.5", "16384.0", "true"):
            with self.subTest(value=bad):
                out = self._probe(f"[routing]\nrouter_ctx = {bad}\n")
                self.assertEqual(out["config"]["ROUTER_CTX"], 16384)
                self.assertEqual(self._user_chars(out),
                                 {"classify_intent": 2000, "_route_domain": 2000},
                                 f"router_ctx {bad} was not rejected")
                self._assert_rejected(out, "[routing].router_ctx")

    def test_non_ascii_digit_router_ctx_env_does_not_crash(self):
        # "²".isdigit() is True but int("²") raises ValueError.
        out = self._probe(env={"MIOS_ROUTING_ROUTER_CTX": "²"})
        self.assertEqual(out["config"]["ROUTER_CTX"], _SSOT["routing"]["router_ctx"])
        self._assert_rejected(out, "MIOS_ROUTING_ROUTER_CTX")

    def test_unknown_bypass_modes_restore_the_legacy_mode(self):
        # An empty string in a higher tier means "inherit" to the tier loader,
        # so it never reaches config; whitespace does, and is rejected.
        for bad in ('"yolo"', '"  "', '"on"', "1", "true"):
            with self.subTest(value=bad):
                out = self._probe(
                    f"[routing]\nprefilter_conversational_bypass_mode = {bad}\n",
                    text="hello there")
                self.assertEqual(out["config"]["PREFILTER_CONVERSATIONAL_BYPASS_MODE"],
                                 "model")
                self.assertEqual(out["intent"], {"action": "chat", "reply": "hi"},
                                 f"bypass mode {bad} was not rejected")
                self._assert_rejected(out, "[routing].prefilter_conversational_bypass_mode")


class Validators(unittest.TestCase):
    """The accept functions in isolation (pure, no I/O)."""

    @classmethod
    def setUpClass(cls):
        if str(_AGENT_PIPE) not in sys.path:
            sys.path.insert(0, str(_AGENT_PIPE))
        import mios_pipe.kernel.config as config
        cls.K = config

    def test_timeout(self):
        accept = self.K._accept_timeout_s
        self.assertEqual(accept(6), 6.0)
        self.assertEqual(accept(" 0.5 "), 0.5)
        for bad in (0, -1, "x", None, True, float("nan"), float("inf"), "1e400", [6]):
            with self.subTest(value=bad):
                self.assertIsNone(accept(bad))

    def test_ctx(self):
        accept = self.K._accept_ctx_tokens
        self.assertEqual(accept(16384), 16384)
        self.assertEqual(accept(" 65536 "), 65536)
        for bad in (0, -5, 1.5, 16384.0, "16384.0", "²", "", True, None, [1]):
            with self.subTest(value=bad):
                self.assertIsNone(accept(bad))

    def test_bypass_mode(self):
        accept = self.K._accept_bypass_mode
        self.assertEqual(accept("model"), "model")
        self.assertEqual(accept(" Off "), "off")
        for bad in ("", "on", "yolo", 1, True, None):
            with self.subTest(value=bad):
                self.assertIsNone(accept(bad))


if __name__ == "__main__":
    unittest.main()
